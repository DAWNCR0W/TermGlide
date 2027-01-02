//! Run the actual TTY entry point with a local, self-contained Chrome document.
#![cfg(unix)]

use std::error::Error;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, PtySize, native_pty_system};
use tg_browser::{ExternalEngineError, discover_external_engine};
use tg_core::{Cancellation, SystemClock};
use tg_terminal::{TerminalTransactionControl, decode_external_frame_png_base64_controlled};

const DOCUMENT: &str = r#"<!doctype html><meta charset="utf-8">
<style>body{margin:0;background:white;color:black}h1{margin:8px;font:24px monospace}</style>
<h1>한글</h1>
<script>
const heading = document.querySelector('h1');
document.onkeydown = event => {
    if (event.key === 'x') {
        heading.textContent = 'Pressed';
        document.body.style.background = 'lime';
    }
};
document.onclick = () => {
    // A compositor update can arrive before the click handler finishes its work.
    document.body.style.background = 'silver';
    setTimeout(() => {
        heading.textContent = 'Clicked';
        document.body.style.background = 'cyan';
    }, 150);
};
</script>"#;
const STATUS: &[u8] = b"\x1b[18;1H\x1b[0m\x1b[2K";
const MAX_CAPTURE: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

struct Session {
    child: Box<dyn Child + Send + Sync>,
    input: Box<dyn Write + Send>,
    output: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    deadline: Instant,
}

impl Drop for Session {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) && self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}

impl Session {
    fn start(renderer: &str, browser: &std::path::Path) -> Result<Self, Box<dyn Error>> {
        Self::open(renderer, browser, DOCUMENT, &[])
    }

    fn open(
        renderer: &str,
        browser: &std::path::Path,
        document: &str,
        args: &[&str],
    ) -> Result<Self, Box<dyn Error>> {
        let pair = native_pty_system().openpty(PtySize {
            rows: 18,
            cols: 64,
            pixel_width: 512,
            pixel_height: 288,
        })?;
        let mut reader = pair.master.try_clone_reader()?;
        let input = pair.master.take_writer()?;
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_termglide"));
        command.args(["--renderer", renderer, "--browser-executable"]);
        command.arg(browser);
        command.args(args);
        if !document.is_empty() {
            let encoded = url::form_urlencoded::byte_serialize(document.as_bytes())
                .collect::<String>()
                .replace('+', "%20");
            command.arg(format!("data:text/html;charset=utf-8,{encoded}"));
        }
        command.env("TERM", "xterm-256color");
        command.env("TERMGLIDE_UI_LANGUAGE", "en");
        command.env("COLORTERM", "truecolor");
        command.env(
            "TERMGLIDE_CONFIG_HOME",
            std::env::temp_dir().join(format!("termglide-pty-{}", std::process::id())),
        );
        command.env_remove("NO_COLOR");
        command.env_remove("TERMGLIDE_CELL_SIZE");
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);

        // PTY reads can block indefinitely, so keep them off the test thread.
        let (sender, output) = mpsc::sync_channel(8);
        let session = Self {
            child,
            input,
            output,
            pending: Vec::new(),
            deadline: Instant::now() + TIMEOUT,
        };
        thread::Builder::new().spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(count) = reader.read(&mut buf) {
                if count == 0 || sender.send(buf[..count].to_vec()).is_err() {
                    break;
                }
            }
        })?;
        Ok(session)
    }

    fn until(&mut self, marker: &[u8]) -> Result<String, Box<dyn Error>> {
        let mut offset = 0;
        loop {
            if let Some(pos) = self.pending[offset..]
                .windows(marker.len())
                .position(|w| w == marker)
            {
                let tail = self.pending.split_off(offset + pos + marker.len());
                return Ok(String::from_utf8(std::mem::replace(
                    &mut self.pending,
                    tail,
                ))?);
            }
            offset = self.pending.len().saturating_sub(marker.len() - 1);
            let chunk = self
                .output
                .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))?;
            if self.pending.len() + chunk.len() > MAX_CAPTURE {
                return Err("unexpectedly large PTY output".into());
            }
            self.pending.extend(chunk);
        }
    }

    // A status row delimits a write, not a completed user action. Wait for the
    // observable result within the same byte and absolute time limits.
    fn repaint(
        &mut self,
        renderer: &str,
        text: &str,
        rgb: [u8; 3],
        sixel: &str,
    ) -> Result<String, Box<dyn Error>> {
        let mut received = 0;
        loop {
            let frame = self
                .until(STATUS)
                .map_err(|error| format!("{renderer} did not display {text}: {error}"))?;
            received += frame.len();
            if received > MAX_CAPTURE || Instant::now() >= self.deadline {
                return Err(
                    format!("{renderer} exceeded the capture budget waiting for {text}").into(),
                );
            }
            let ready = match renderer {
                "hybrid" => frame.contains(text),
                "sixel" => frame.contains(sixel),
                "kitty" => kitty_background(&frame)? == Some(rgb),
                _ => return Err("unknown test renderer".into()),
            };
            if ready {
                return Ok(frame);
            }
        }
    }

    fn finish(&mut self) -> Result<String, Box<dyn Error>> {
        self.input.write_all(b"\x03")?;
        let tail = self.until(b"\x1b[?1049l")?;
        loop {
            if let Some(status) = self.child.try_wait()? {
                if !status.success() {
                    return Err(format!("TermGlide exited with {status}").into());
                }
                break;
            }
            if Instant::now() >= self.deadline {
                return Err("TermGlide did not exit after Ctrl-C".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(tail)
    }
}

// The last pixel in a band is clear of the heading. Its color distinguishes
// the final browser paint from the intermediate gray frame.
fn kitty_background(frame: &str) -> Result<Option<[u8; 3]>, Box<dyn Error>> {
    let Some((_, tail)) = frame.rsplit_once("\x1b_Ga=T,") else {
        return Ok(None);
    };
    let mut png = String::new();
    for chunk in tail.split("\x1b_G") {
        let (header, body) = chunk.split_once(';').ok_or("missing Kitty payload")?;
        png.push_str(
            body.split_once("\x1b\\")
                .ok_or("unterminated Kitty chunk")?
                .0,
        );
        if header.split(',').any(|field| field == "m=0") {
            break;
        }
    }
    let cancellation = Cancellation::new();
    let clock = SystemClock::default();
    let control = TerminalTransactionControl::new(&cancellation, &clock, None);
    let image = decode_external_frame_png_base64_controlled(&png, Default::default(), &control)?;
    Ok(image.pixels().last().map(|p| [p.red, p.green, p.blue]))
}

struct SlowServer {
    listener: TcpListener,
    sockets: Vec<TcpStream>,
}

impl SlowServer {
    fn open() -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            sockets: Vec::new(),
        })
    }

    fn url(&self) -> std::io::Result<String> {
        Ok(format!("http://{}/slow", self.listener.local_addr()?))
    }

    // Keep preconnects open. Wait for the actual request without sleeping
    // for a guessed page-load duration or responding to the wrong socket.
    fn request(&mut self, path: &str, deadline: Instant) -> Result<TcpStream, Box<dyn Error>> {
        let expected = format!("GET {path} ");
        while Instant::now() < deadline {
            match self.listener.accept() {
                Ok((socket, _)) if self.sockets.len() < 16 => {
                    socket.set_nonblocking(true)?;
                    self.sockets.push(socket);
                }
                Ok(_) => return Err("too many connections for one navigation".into()),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            let mut bytes = [0; 16384];
            for index in 0..self.sockets.len() {
                if let Ok(n) = self.sockets[index].peek(&mut bytes)
                    && bytes[..n].starts_with(expected.as_bytes())
                    && let Some(end) = bytes[..n].windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let mut socket = self.sockets.swap_remove(index);
                    socket.set_nonblocking(false)?;
                    socket.set_read_timeout(Some(Duration::from_secs(1)))?;
                    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
                    socket.read_exact(&mut bytes[..end + 4])?;
                    return Ok(socket);
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(format!("browser did not request {path}").into())
    }
}

#[test]
fn ctrl_c_stops_a_navigation_while_the_server_is_still_waiting_to_respond()
-> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut server = SlowServer::open()?;
    let mut session = Session::open("hybrid", &browser, "", &[&server.url()?])?;
    let socket = server.request("/slow", session.deadline)?;
    session.until(b"Loading page")?;
    // The server never answers. A burst of queued key events must not
    // prevent the input pump from reaching the following Ctrl-C.
    session.input.write_all(&[b'x'; 512])?;
    session.deadline = Instant::now() + Duration::from_secs(5);
    let tail = session.finish()?;
    assert!(tail.contains("\x1b[?25h"));
    drop(socket);
    Ok(())
}

#[test]
fn rejected_pastes_leave_the_form_and_session_intact() -> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let page = r#"<!doctype html><body style="font:22px monospace">
        <div id="status"></div><textarea id="box"></textarea>
        <script>
            const box = document.getElementById('box'), label = document.getElementById('status');
            box.focus();
            label.textContent = 'Ready';
            box.oninput = () => {
                label.textContent = box.value === 'ab' ? 'Start' : box.value === 'abcd' ? 'Done' : 'Unexpected';
                document.body.style.background = box.value === 'ab' ? 'silver' : 'white';
            };
        </script>"#;
    let mut session = Session::open("hybrid", &browser, page, &[])?;
    session.until(b"Ready")?;
    session.input.write_all(b"\x1b[200~ab\x1b[201~")?;
    session.until(b"Start")?;
    session.input.write_all(b"\x1b[200~not\0text\x1b[201~")?;
    session.until(b"Paste rejected (NUL byte)")?;
    let oversized = "x".repeat(tg_browser::ExternalInputLimits::BROWSER_DEFAULT.max_text_bytes + 1);
    write!(session.input, "\x1b[200~{oversized}\x1b[201~")?;
    session.until(b"Paste rejected (over 64 KiB)")?;
    session.input.write_all(b"\x1b[200~cd\x1b[201~")?;
    session.until(b"Done")?;
    session.finish()?;
    Ok(())
}

#[test]
fn an_unfinished_image_does_not_delay_the_first_text_paint() -> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut server = SlowServer::open()?;
    let mut session = Session::open("hybrid", &browser, "", &[&server.url()?])?;
    let mut request = server.request("/slow", session.deadline)?;
    let document = r#"<!doctype html><body style="font:22px monospace">
        <p id="state">Readable</p><img src="/asset">
        <script>window.onload=()=>document.getElementById("state").textContent="Finished"</script>"#;
    write!(
        request,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{document}",
        document.len()
    )?;
    drop(request);
    let mut image = server.request("/asset", session.deadline)?;
    session.deadline = Instant::now() + Duration::from_secs(6);
    session.until(b"Readable")?;
    image.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    session.until(b"Finished")?;
    session.finish()?;
    Ok(())
}

#[test]
fn a_small_braille_view_can_repeatedly_show_and_clear_demo_hints() -> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut session = Session::open("braille", &browser, "", &["--demo"])?;
    session.until(b"g URL")?;
    session.input.write_all(b"h")?;
    session.until(b"Tab Select")?;
    session.input.write_all(b"\t\t")?;
    session.until(b"Change sky")?;
    session.input.write_all(b"\x1b")?;
    session.until(b"g URL")?;
    session.input.write_all(b"h")?;
    session.until(b"Tab Select")?;
    session.input.write_all(b"s")?;
    session.until(b"g URL")?;
    session.input.write_all(b"r")?;
    session.until(b"Moonlight")?;
    session.finish()?;
    Ok(())
}

#[test]
fn limited_palettes_keep_text_without_extended_colors() -> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for (renderer, color) in [("auto", "mono"), ("hybrid", "16")] {
        let mut session = Session::open(renderer, &browser, DOCUMENT, &["--color", color])?;
        let frame = session.until("한글".as_bytes())?;
        assert!(!frame.contains("38;") && !frame.contains("48;"));
        session.finish()?;
    }
    Ok(())
}

#[test]
fn the_korean_start_menu_switches_language_without_starting_chrome() -> Result<(), Box<dyn Error>> {
    let missing = std::env::temp_dir().join("termglide-missing-test-browser");
    let mut session = Session::open("hybrid", &missing, "", &["--ui-language", "ko"])?;
    session.until("주소 (Esc)>".as_bytes())?;
    session.input.write_all(b"\x0b")?;
    session.until("탭과 명령 검색".as_bytes())?;
    session.input.write_all(b"english\r")?;
    session.until(b"URL (Esc)>")?;
    session.input.write_all("\x0b한국어\r".as_bytes())?;
    session.until("주소 (Esc)>".as_bytes())?;
    session.finish()?;
    Ok(())
}

#[test]
fn help_and_command_search_can_run_before_the_browser_exists() -> Result<(), Box<dyn Error>> {
    let none = std::env::temp_dir().join("termglide-no-such-browser");
    let mut session = Session::open("hybrid", &none, "", &[])?;
    session.until(b"URL (Esc)>")?;
    session.input.write_all(b"draft")?;
    session.until(b"draft")?;
    session.input.write_all(b"\x1bOP\x0b")?;
    session.until(b"Try the offline demo")?;
    session.input.write_all(b"\x1b")?;
    session.until(b"draft")?;
    session.finish()?;
    Ok(())
}

#[test]
fn a_slow_terminal_reader_catches_up_after_the_last_animation_frame() -> Result<(), Box<dyn Error>>
{
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut server = SlowServer::open()?;
    let mut session = Session::open("hybrid", &browser, "", &[&server.url()?])?;
    let mut request = server.request("/slow", session.deadline)?;
    let document = r#"<!doctype html><body style="margin:0;font:22px monospace">
        <div>Ready</div><div id="sky" style="height:80vh"></div>
        <script>
        const sky = document.getElementById('sky');
        let count = 0;
        function paint() {
            if (++count < 36) {
                sky.style.background = 'linear-gradient(' + count * 11 + 'deg, red, yellow)';
                requestAnimationFrame(paint);
            } else {
                sky.style.background = 'rgb(18,52,86)';
                requestAnimationFrame(() => requestAnimationFrame(() => fetch('/finished')));
            }
        }
        document.onkeydown = event => {
            if (event.key === 'x' && !count) requestAnimationFrame(paint);
        };
        </script>"#;
    write!(
        request,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{document}",
        document.len()
    )?;
    drop(request);
    session.until(b"Ready")?;
    session.input.write_all(b"x")?;
    // Stop draining the bounded PTY reader until the page has painted its
    // final solid color. No further input or page changes should be needed.
    let mut done = server.request("/finished", session.deadline)?;
    done.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")?;
    session.until(b"48;2;18;52;86m")?;
    session.finish()?;
    Ok(())
}

#[test]
fn slow_frame_budget_still_displays_the_last_paint_and_accepts_input() -> Result<(), Box<dyn Error>>
{
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    // Use disjoint glyphs for the last frame. Chrome can coalesce the
    // intermediate paints. In a direct Waiting -> Settled transition the
    // fourth 't' is unchanged, so a valid ANSI diff contains "Set" and "led"
    // separated by cursor movement instead of a contiguous "Settled".
    let document = r#"<!doctype html><body style="font:22px monospace">
        <p id="counter">Waiting</p>
        <script>
        document.onkeydown = event => {
            const output = document.getElementById("counter");
            if (event.key === "y") output.textContent = "Accepted";
            if (event.key !== "x") return;
            let index = 0;
            function paint() {
                output.textContent = "Frame " + (++index);
                if (index < 12) requestAnimationFrame(paint);
                else output.textContent = "SETTLED";
            }
            paint();
        };
        </script>"#;
    let mut session = Session::open("hybrid", &browser, document, &["--max-fps", "2"])?;
    session.repaint("hybrid", "Waiting", [0; 3], "")?;
    session.input.write_all(b"x")?;
    session.repaint("hybrid", "SETTLED", [0; 3], "")?;
    session.input.write_all(b"y")?;
    session.repaint("hybrid", "Accepted", [0; 3], "")?;
    session.finish()?;
    Ok(())
}

#[test]
fn live_terminal_renders_and_repaints_then_restores_the_pty() -> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for renderer in ["kitty", "sixel", "hybrid"] {
        let mut session = Session::start(renderer, &browser)?;
        let first = session.until(STATUS)?;
        session.input.write_all(b"x")?;
        let second = session.repaint(renderer, "Pressed", [0, 255, 0], ";2;0;100;0")?;
        session.input.write_all(b"\x1b[<0;8;6M\x1b[<0;8;6m")?;
        let third = session.repaint(renderer, "Clicked", [0, 255, 255], ";2;0;100;100")?;
        let tail = session.finish()?;

        assert!(first.contains("\x1b[?1049h"));
        let frames = [&first, &second, &third];
        if renderer == "hybrid" {
            assert!(first.contains("한글"));
            assert!(second.contains("Pressed"));
            assert!(third.contains("Clicked"));
        } else {
            for frame in frames {
                assert!(frame.contains("\x1b\\"));
                if renderer == "kitty" {
                    assert!(frame.contains("\x1b_Ga=T,f=100"));
                    assert!(frame.contains("iVBORw0KGgo"));
                } else {
                    assert!(frame.contains("\x1bP0;1;0q"));
                }
            }
            assert_ne!(second, third);
            if renderer == "kitty" {
                assert!(tail.contains("\x1b_Ga=d,d=I,i="));
            } else {
                // The key and the click produce distinct, full-page Sixel colors.
                assert!(second.contains(";2;0;100;0"));
                assert!(third.contains(";2;0;100;100"));
            }
        }
        assert!(tail.contains("\x1b[?25h"));
        assert!(tail.contains("\x1b[?2004l"));
    }
    Ok(())
}

#[test]
fn inactive_tabs_pause_until_selected_and_unload_only_after_confirmation()
-> Result<(), Box<dyn Error>> {
    let browser = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let doc = r#"<!doctype html><body style="font:20px monospace"><p>First page</p><p id=state>Fresh</p>
        <script>
            let paused=false;
            document.addEventListener('freeze',()=>paused=true);
            document.addEventListener('resume',()=>{if(paused) document.querySelector('#state').textContent='Resumed';});
        </script>"#;
    let mut pty = Session::open(
        "hybrid",
        &browser,
        doc,
        &[
            "--freeze-background",
            "--tab",
            "data:text/html,%3Cp%3ESecond%20page%3C/p%3E",
        ],
    )?;
    pty.until(b"Fresh")?;
    pty.input.write_all(b"\x0e")?;
    pty.until(b"Second page")?;
    pty.input.write_all(b"\x0bunload\r")?;
    pty.until(b"Unsaved work")?;
    pty.input.write_all(b"\x1b")?;
    pty.until(b"Second page")?;
    pty.input.write_all(b"\x10")?;
    pty.until(b"Resumed")?;
    pty.input.write_all(b"\x0e")?;
    pty.until(b"Second page")?;
    pty.input.write_all(b"\x0bunload\r")?;
    pty.until(b"Unsaved work")?;
    pty.input.write_all(b"y")?;
    pty.until(b"Inactive pages unloaded")?;
    pty.input.write_all(b"\x10")?;
    pty.until(b"Fresh")?;
    pty.finish()?;
    Ok(())
}
