use std::error::Error;
use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};
use termglide::external::{
    ExternalEnginePolicies, ExternalRenderLimits, ExternalRenderRequest, ExternalViewport,
};
use termglide::interactive::InteractiveEvent;
use termglide::{
    ExternalInteractiveExitReason, ExternalInteractiveLimits, run_external_interactive,
};
use tg_browser::{ExternalEngineError, ShellInputEvent, discover_external_engine};
use tg_core::Cancellation;
use tg_terminal::{
    Backend, ColorLevel, InputEvent, KeyCode, KeyEventKind, Modifiers, TerminalCapabilities,
};

type TestResult = Result<(), Box<dyn Error>>;

async fn run_fixture(
    document: &str,
    events: impl Stream<Item = InteractiveEvent> + Unpin,
) -> Result<Option<String>, Box<dyn Error>> {
    let executable = match discover_external_engine(None) {
        Ok(path) => path,
        Err(ExternalEngineError::ExecutableNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // Unlike form data, a data URL treats '+' literally.
    let encoded = url::form_urlencoded::byte_serialize(document.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    let request = ExternalRenderRequest {
        target: format!("data:text/html;charset=utf-8,{encoded}"),
        policies: ExternalEnginePolicies {
            executable_override: Some(executable),
            ..ExternalEnginePolicies::default()
        },
        viewport: ExternalViewport {
            width: 640,
            height: 360,
            device_scale: 1.0,
        },
        terminal_columns: 64,
        terminal_rows: 18,
        backend: Backend::Cells,
        capabilities: TerminalCapabilities {
            color: ColorLevel::TrueColor,
            dumb: false,
        },
        limits: ExternalRenderLimits {
            max_bytes: 128 * 1024,
            max_cells: 4096,
        },
    };
    let limits = ExternalInteractiveLimits {
        max_events: 64,
        max_relaunches: 0,
        ..ExternalInteractiveLimits::default()
    };
    let mut output = Vec::new();
    let report = run_external_interactive(
        request,
        events.map(Ok),
        &mut output,
        &Cancellation::new(),
        limits,
    )
    .await?;
    assert_eq!(report.reason, ExternalInteractiveExitReason::Quit);
    Ok(Some(String::from_utf8(output)?))
}

fn input(event: InputEvent) -> InteractiveEvent {
    InteractiveEvent::Input(ShellInputEvent::Terminal(event))
}

fn key(code: KeyCode, modifiers: Modifiers) -> [InteractiveEvent; 2] {
    [KeyEventKind::Press, KeyEventKind::Release].map(|kind| {
        let text = match code {
            KeyCode::Character(ch) if kind == KeyEventKind::Press && modifiers.is_empty() => {
                Some(ch.to_string())
            }
            _ => None,
        };
        input(InputEvent::Key {
            code: code.clone(),
            modifiers,
            kind,
            shifted_key: None,
            base_layout_key: None,
            text,
        })
    })
}

#[tokio::test]
async fn editable_fields_receive_typing_but_address_edits_stay_local() -> TestResult {
    let document = r#"<!doctype html>
        <input id="field" autofocus><div id="result"></div>
        <script>
        const field = document.getElementById('field');
        const result = document.getElementById('result');
        let down = '', up = '';
        function update() {
            result.textContent = 'Value=' + field.value + ' Down=' + down + ' Up=' + up;
        }
        document.addEventListener('keydown', event => { down += event.key; update(); });
        document.addEventListener('keyup', event => { up += event.key; update(); });
        field.addEventListener('input', update);
        field.focus();
        </script>"#;

    let mut events = Vec::new();
    for ch in "gl+-rf".chars() {
        events.extend(key(KeyCode::Character(ch), Modifiers::empty()));
    }
    events.extend(key(KeyCode::Character('l'), Modifiers::CONTROL));
    events.push(input(InputEvent::Paste("private한x".to_owned())));
    events.extend(key(KeyCode::Left, Modifiers::empty()));
    events.extend(key(KeyCode::Backspace, Modifiers::empty()));
    events.push(InteractiveEvent::Resize {
        columns: 80,
        rows: 24,
    });
    events.extend(key(KeyCode::Escape, Modifiers::empty()));

    events.extend(key(KeyCode::Character('l'), Modifiers::CONTROL));
    events.push(input(InputEvent::Paste("https://[".to_owned())));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Character('!'), Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);

    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.contains("private한x"));
    assert!(ansi.contains("private\x1b[7mx"));
    assert!(ansi.contains("\x1b[24;1H"));
    assert!(ansi.contains("Invalid address"));
    assert!(ansi.contains("Value=gl+-rf! Down=gl+-rf! Up=gl+-rf!"));
    Ok(())
}

#[tokio::test]
async fn delayed_page_paint_is_visible_without_further_input() -> TestResult {
    let document = r#"<!doctype html>
        <body style="background:black">
        <script>
        document.addEventListener('keydown', () => {
            setTimeout(() => { document.body.style.background = 'white'; }, 750);
        }, { once: true });
        </script>"#;
    // The event stream is first polled after the black frame is published.
    // Arm the page timer then, so even a slow Chrome startup cannot race that
    // first capture. No subsequent key or resize triggers the white frame.
    let events = stream::iter(key(KeyCode::Character('x'), Modifiers::empty()))
        .chain(stream::once(async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            InteractiveEvent::Quit
        }))
        .boxed();
    let Some(ansi) = run_fixture(document, events).await? else {
        return Ok(());
    };
    let (_, after_black) = ansi
        .split_once("48;2;0;0;0m")
        .ok_or("missing initial frame")?;
    assert!(after_black.contains("48;2;255;255;255m"));
    Ok(())
}

#[tokio::test]
async fn filtered_link_list_shows_the_destination_and_stays_local() -> TestResult {
    let document = r#"<!doctype html>
        <a href="https://example.org/path?hidden=1">설치 안내</a>
        <a href="https://example.com/">Other page</a>
        <a hidden href="https://example.net/">Hidden item</a>
        <p id="state">No typing</p>
        <script>document.onkeydown = () => document.getElementById('state').innerText = 'Leaked';</script>"#;
    let mut events = Vec::new();
    events.extend(key(KeyCode::Character('f'), Modifiers::empty()));
    events.push(input(InputEvent::Paste("설치".into())));
    events.extend(key(KeyCode::Escape, Modifiers::empty()));
    events.extend(key(KeyCode::Character('r'), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.contains("Links 1/2"));
    assert!(ansi.contains("Links 1/1"));
    assert!(ansi.contains("https://example.org  설치 안내"));
    assert!(!ansi.contains("hidden=1"));
    assert!(!ansi.contains("Hidden item"));
    assert!(ansi.contains("No typing"));
    Ok(())
}

#[tokio::test]
async fn page_dialogs_dismiss_without_confirming_or_echoing_messages() -> TestResult {
    let document = r#"<!doctype html><p id="result">Waiting</p>
        <script>
        document.onkeydown = () => {
            alert('DIALOG_ONLY');
            const decision = confirm('DIALOG_ONLY');
            const value = prompt('DIALOG_ONLY');
            document.getElementById('result').textContent = 'confirm=' + decision + ' prompt=' + value;
        };
        </script>"#;
    let mut events = Vec::from(key(KeyCode::Character('x'), Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = tokio::time::timeout(
        Duration::from_secs(25),
        run_fixture(document, stream::iter(events)),
    )
    .await??
    else {
        return Ok(());
    };
    assert!(ansi.contains("confirm=false prompt=null"));
    assert!(!ansi.contains("DIALOG_ONLY"));
    Ok(())
}

#[tokio::test]
async fn keyboard_hints_click_the_real_visible_node_and_keep_local_keys_out_of_the_page()
-> TestResult {
    let document = r#"<!doctype html><meta charset=utf-8>
        <button hidden>Hidden</button>
        <button disabled>Disabled</button>
        <button style="opacity:0">Transparent</button>
        <button onclick="record(event)">Choose</button>
        <p id="result">Waiting</p>
        <script>
          let keys = '';
          document.addEventListener('keydown', event => keys += event.key);
          document.addEventListener('keyup', event => keys += event.key);
          function record(e) {
            document.getElementById('result').textContent = 'Clicked trusted=' + e.isTrusted + ' keys=[' + keys + ']';
          }
          // Do not use this site's replacement DOM helpers to resolve input.
          document.elementFromPoint = () => null;
        </script>"#;
    let mut events = Vec::new();
    events.extend(key(KeyCode::Character('h'), Modifiers::empty()));
    events.push(input(InputEvent::Paste("a".into())));
    events.extend(key(KeyCode::Tab, Modifiers::empty()));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.contains("Hints  1"));
    assert!(ansi.contains("Hints  A"));
    assert!(ansi.contains("Clicked trusted=true keys=[]"));
    Ok(())
}

#[tokio::test]
async fn overlapping_hint_keys_do_not_release_into_the_activated_control() -> TestResult {
    let document = r#"<!doctype html><meta charset=utf-8>
        <style>button {width:90px;height:45px}</style>
        <p id="log">Waiting</p>
        <script>
        const output = document.getElementById("log");
        for(let i=0;i<18;i++){
            const button = document.createElement("button");
            button.textContent = String(i+1);
            button.onclick = () => output.textContent = "Choice " + (i+1);
            document.body.appendChild(button);
        }
        document.onkeyup = event => output.textContent += " leaked " + event.key;
        </script>"#;
    let mut events = Vec::from(key(KeyCode::Character('h'), Modifiers::empty()));
    let [down_s, up_s] = key(KeyCode::Character('s'), Modifiers::empty());
    let [down_a, up_a] = key(KeyCode::Character('a'), Modifiers::empty());
    events.extend([down_s, down_a, up_s, up_a]);
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.contains("Choice 17"));
    assert!(!ansi.contains("leaked"));
    Ok(())
}

#[tokio::test]
async fn reader_outline_and_keyboard_search_respect_hidden_headings() -> TestResult {
    let document = r#"<!doctype html><meta charset=utf-8>
        <h1>Start</h1><h2 hidden>Hidden</h2><p>안녕하세요</p>
        <h2>도시<br>안내</h2><p>Search ÖL twice ÖL</p>"#;
    let mut events = Vec::new();
    for code in [
        KeyCode::Function(2),
        KeyCode::Character('o'),
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Character('/'),
    ] {
        events.extend(key(code, Modifiers::empty()));
    }
    events.push(input(InputEvent::Paste("öl".into())));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Character('n'), Modifiers::empty()));
    events.extend(key(KeyCode::Character('r'), Modifiers::CONTROL));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.contains("Outline 2/2"));
    assert!(ansi.contains("도시 안내"));
    assert!(ansi.contains("twice \x1b[7mÖL\x1b[0m"));
    assert!(ansi.matches("Match 2/2").count() >= 2);
    Ok(())
}

#[tokio::test]
async fn page_search_wraps_without_sending_keys_or_form_values() -> TestResult {
    let document = r#"<!doctype html><meta charset=utf-8>
        <input autofocus value="PrivateText"><p>가까운 <strong>바다</strong> [.*]</p>
        <p hidden>가까운 바다 [.*]</p>
        <p>두 번째 가까운 바다 [.*]</p>
        <p id="log">No keys received</p>
        <script>
          document.onkeydown = document.onkeyup = () => document.getElementById("log").textContent="Unexpected local shortcut";
          document.createRange = () => {throw Error("page override")};
        </script>"#;
    let mut events = Vec::from(key(KeyCode::Character('f'), Modifiers::CONTROL));
    events.push(input(InputEvent::Paste("가까운 바다 [.*]".into())));
    for code in [KeyCode::Enter, KeyCode::Enter, KeyCode::Down, KeyCode::Up] {
        events.extend(key(code, Modifiers::empty()));
    }
    events.extend(key(KeyCode::Character('f'), Modifiers::CONTROL));
    events.push(input(InputEvent::Paste("PrivateText".into())));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Escape, Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.matches("Find 1/2").count() >= 2);
    assert!(ansi.matches("Find 2/2").count() >= 2);
    assert!(ansi.contains("Find 0/0"));
    assert!(ansi.contains("No keys received"));
    assert!(!ansi.contains("Unexpected local shortcut"));
    Ok(())
}
