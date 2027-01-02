//! Exercise the interactive runner against real, isolated Chrome pages.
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
    Backend, ColorLevel, InputEvent, KeyCode, KeyEventKind, Modifiers, MouseButton,
    TerminalCapabilities,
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
    let request = ExternalRenderRequest {
        target: data_url(document),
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
        max_events: 96,
        max_relaunches: 0,
        ..ExternalInteractiveLimits::default()
    };
    let mut output = Vec::new();
    let report = tokio::time::timeout(
        Duration::from_secs(30),
        run_external_interactive(
            request,
            events.map(Ok),
            &mut output,
            &Cancellation::new(),
            limits,
        ),
    )
    .await??;
    assert_eq!(report.reason, ExternalInteractiveExitReason::Quit);
    Ok(Some(String::from_utf8(output)?))
}

fn data_url(document: &str) -> String {
    // Unlike form data, a data URL treats '+' literally.
    let encoded = url::form_urlencoded::byte_serialize(document.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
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

fn ctrl(ch: char) -> [InteractiveEvent; 2] {
    key(KeyCode::Character(ch), Modifiers::CONTROL)
}

fn alt(ch: char) -> [InteractiveEvent; 2] {
    key(KeyCode::Character(ch), Modifiers::ALT)
}

#[tokio::test]
async fn live_tabs_preserve_the_dom_reader_search_and_restore_closed_urls() -> TestResult {
    let first = r#"<!doctype html><title>First</title>
        <input autofocus id="field"><p id="result">Empty</p>
        <script>
        const field = document.getElementById('field');
        field.oninput = () => document.getElementById('result').textContent = 'Value=' + field.value;
        field.focus();
        </script>"#;
    let second = data_url("<title>Second</title><p>Second document</p>");
    let mut events = vec![input(InputEvent::Paste("saved".to_owned()))];
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.extend(key(KeyCode::Character('/'), Modifiers::empty()));
    events.push(input(InputEvent::Paste("saved".to_owned())));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));

    // Create a new tab from the reader. Its address field takes the paste directly.
    events.extend(ctrl('t'));
    events.push(input(InputEvent::Paste(second)));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.extend(ctrl('p'));
    events.extend(ctrl('n'));
    events.extend(alt('1'));
    events.extend(alt('2'));

    // Closing the second tab should return to the first tab's active search.
    events.extend(ctrl('w'));
    events.extend(alt('u'));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));

    // Find a tab in the palette, then edit the original field in the live page.
    events.extend(ctrl('k'));
    events.push(input(InputEvent::Paste("tab 1".to_owned())));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Escape, Modifiers::empty()));
    events.push(input(InputEvent::Paste("-again".to_owned())));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.push(InteractiveEvent::Quit);

    let Some(ansi) = run_fixture(first, stream::iter(events)).await? else {
        return Ok(());
    };
    assert!(ansi.contains("URL (Esc)>"));
    let (_, after_second) = ansi
        .split_once("Second document")
        .ok_or("second reader missing")?;
    let (_, after_previous) = after_second
        .split_once("Match 1/1")
        .ok_or("first search not restored")?;
    let (_, after_next) = after_previous
        .split_once("Second document")
        .ok_or("next tab missing")?;
    let (_, after_alt) = after_next
        .split_once("Match 1/1")
        .ok_or("Alt+1 did not restore search")?;
    let (_, after_close) = after_alt
        .split_once("Second document")
        .ok_or("Alt+2 did not select second tab")?;
    let (_, after_reopen) = after_close
        .split_once("Match 1/1")
        .ok_or("close did not restore search")?;
    let (_, after_restore) = after_reopen
        .split_once("Second document")
        .ok_or("closed URL did not reopen")?;
    assert!(after_restore.contains("Search tabs & commands"));
    assert!(after_restore.contains("Tab 1  First"));
    assert!(
        after_restore.contains("Value=saved-again"),
        "original field was lost or tab selection failed"
    );
    Ok(())
}

#[tokio::test]
async fn closing_a_new_tab_restores_its_opener_even_with_unrelated_tabs() -> TestResult {
    let mut events = Vec::new();
    events.extend(ctrl('t'));
    events.push(input(InputEvent::Paste(data_url("<p>Other tab</p>"))));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(alt('1'));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.extend(ctrl('t'));
    events.push(input(InputEvent::Paste(data_url("<p>Child tab</p>"))));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.extend(ctrl('w'));
    events.push(InteractiveEvent::Quit);

    let Some(ansi) = run_fixture("<p>Return here</p>", stream::iter(events)).await? else {
        return Ok(());
    };
    let (_, after_child) = ansi.split_once("Child tab").ok_or("child did not open")?;
    assert!(
        after_child.contains("Return here"),
        "opener's reader was lost"
    );
    Ok(())
}

#[tokio::test]
async fn closing_the_only_tab_ends_the_session() -> TestResult {
    // No explicit Quit event. A runner that merely ignores Ctrl+W returns EndOfInput.
    run_fixture(
        "<title>Last</title><p>Last tab</p>",
        stream::iter(ctrl('w')),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn clicking_a_popup_opens_a_tab_and_preserves_the_opener() -> TestResult {
    let document = r#"<!doctype html><title>Opener</title>
        <button style="position:fixed;inset:0">Opener content</button>
        <script>
        document.querySelector('button').onclick = () => {
            const popup = window.open('about:blank', '_blank');
            popup.document.title = 'Popup';
            popup.document.body.textContent = 'Popup content';
        };
        </script>"#;
    let click = [true, false].map(|pressed| {
        input(InputEvent::Mouse {
            button: MouseButton::Left,
            column: 8,
            row: 5,
            pressed,
            modifiers: Modifiers::empty(),
        })
    });
    // Chrome can announce Target.targetCreated after the click response.
    let read_popup = stream::once(async {
        tokio::time::sleep(Duration::from_millis(450)).await;
        key(KeyCode::Function(2), Modifiers::empty())
    })
    .flat_map(stream::iter);
    let events = stream::iter(click)
        .chain(read_popup)
        .chain(stream::iter(ctrl('w')))
        .chain(stream::iter(key(KeyCode::Function(2), Modifiers::empty())))
        .chain(stream::once(async { InteractiveEvent::Quit }))
        .boxed();
    let Some(ansi) = run_fixture(document, events).await? else {
        return Ok(());
    };
    let (_, after_popup) = ansi
        .split_once("Popup content")
        .ok_or("new popup was not selected")?;
    assert!(after_popup.contains("Opener content"));
    Ok(())
}

#[tokio::test]
async fn a_duplicate_gets_a_fresh_dom_and_last_tab_tracks_reordering() -> TestResult {
    let document = r#"<!doctype html>
        <p id="result">Fresh original</p>
        <script>document.onkeydown = e => {
            if (e.key==='x') document.getElementById("result").textContent="Edited original";
        };</script>"#;
    let mut events = Vec::from(key(KeyCode::Character('x'), Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.extend(ctrl('k'));
    events.push(input(InputEvent::Paste("탭 복제".into())));
    events.extend(key(KeyCode::Enter, Modifiers::empty()));
    events.extend(key(KeyCode::Function(2), Modifiers::empty()));
    events.extend(key(KeyCode::PageUp, Modifiers::CONTROL | Modifiers::SHIFT));
    events.extend(alt('0'));
    events.extend(alt('0'));
    events.extend(ctrl('w'));
    events.push(InteractiveEvent::Quit);
    let Some(ansi) = run_fixture(document, stream::iter(events)).await? else {
        return Ok(());
    };
    let mut output = ansi.as_str();
    for marker in [
        "Edited original",
        "Fresh original",
        "Edited original",
        "Fresh original",
        "Edited original",
    ] {
        let (_, rest) = output
            .split_once(marker)
            .ok_or_else(|| format!("missing {marker} after duplicate and last-tab movement"))?;
        output = rest;
    }
    Ok(())
}
