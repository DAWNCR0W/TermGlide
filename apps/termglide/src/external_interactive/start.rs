//! The default address prompt needs neither a browser process nor a profile.

use futures_util::{Stream, StreamExt};
use tg_browser::ShellInputEvent;
use tg_core::{Cancellation, SystemClock};
use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers, TerminalTransactionControl};

use super::location::Location;
use super::{
    ExternalInteractiveError as Error, ExternalInteractiveExitReason as Exit,
    ExternalInteractiveState as State, InteractiveError, InteractiveEvent, View, controls, publish,
};
use crate::address_bar::Edit;

pub(super) enum Start {
    Navigate,
    Dispatch(InteractiveEvent),
    Exit(Exit),
}

pub(super) async fn prompt<S: Stream<Item = Result<InteractiveEvent, InteractiveError>> + Unpin>(
    state: &mut State,
    events: &mut S,
    writer: &mut (impl std::io::Write + ?Sized),
    cancel: &Cancellation,
    limit: usize,
) -> Result<Start, Error> {
    let mut redraw = true;
    let mut prev = Vec::new();
    for _ in 0..limit {
        let mut out = Vec::new();
        if redraw {
            controls::draw_help(&mut out, state.columns, state.rows)?;
            redraw = false;
        }
        let mut bar = Vec::new();
        state.draw_controls(&mut bar)?;
        if !out.is_empty() || bar != prev {
            out.extend_from_slice(&bar);
            publish(writer, &out, state.frame.max_ansi_bytes)?;
            prev = bar;
        }
        let event = tokio::select! {
            _=cancel.cancelled()=>return Ok(Start::Exit(Exit::Cancelled)),
            event=events.next()=>match event{Some(event)=>event?,None=>return Ok(Start::Exit(Exit::EndOfInput))},
        };
        match event {
            InteractiveEvent::Quit => return Ok(Start::Exit(Exit::Quit)),
            InteractiveEvent::Resize { columns, rows } => {
                state.screen_rows = rows;
                let rows = state.tabs.rows(rows);
                let (viewport, input) = state.prepare_resize(columns, rows)?;
                state.commit_resize(
                    viewport,
                    input,
                    columns,
                    rows,
                    &TerminalTransactionControl::new(cancel, &SystemClock::default(), None),
                )?;
                redraw = true;
            }
            InteractiveEvent::Input(ShellInputEvent::Terminal(ref input)) => {
                match input {
                    InputEvent::Key {
                        kind: KeyEventKind::Release,
                        ..
                    }
                    | InputEvent::Focus(_) => continue,
                    InputEvent::Mouse { row, .. } if *row < state.rows => continue,
                    InputEvent::Key {
                        code: KeyCode::Character('w' | 'W'),
                        modifiers,
                        ..
                    } if modifiers.contains(Modifiers::CONTROL) && !state.tabs.multiple() => {
                        return Ok(Start::Exit(Exit::Quit));
                    }
                    InputEvent::Key {
                        code: KeyCode::Character('l' | 'L'),
                        modifiers,
                        ..
                    } if modifiers.contains(Modifiers::CONTROL) => {
                        state.controls.address = Some(Location::default());
                        continue;
                    }
                    InputEvent::Key {
                        code: KeyCode::Function(_),
                        ..
                    }
                    | InputEvent::Mouse { .. } => return Ok(Start::Dispatch(event)),
                    InputEvent::Key {
                        code, modifiers, ..
                    } if modifiers.contains(Modifiers::ALT)
                        || (modifiers.contains(Modifiers::CONTROL)
                            && !matches!(code, KeyCode::Character('u' | 'U'))) =>
                    {
                        return Ok(Start::Dispatch(event));
                    }
                    _ => {}
                }
                state.controls.notice = None;
                if state.controls.address.is_none() {
                    if matches!(
                        input,
                        InputEvent::Key {
                            code: KeyCode::Escape,
                            ..
                        }
                    ) {
                        continue;
                    }
                    state.controls.address = Some(Location::default());
                    if matches!(
                        input,
                        InputEvent::Key {
                            code: KeyCode::Character('g'),
                            ..
                        }
                    ) {
                        continue;
                    }
                }
                let bar = state.controls.address.get_or_insert_default();
                match bar.edit(input) {
                    Edit::Submit => {
                        if bar.text().trim().is_empty() {
                            continue;
                        }
                        let Some(url) =
                            controls::address_url(bar.text(), &state.controls.search_template)
                        else {
                            state.controls.address = None;
                            state.controls.notice = Some("Invalid address");
                            continue;
                        };
                        state.target = url;
                        state.controls.address = None;
                        state.controls.view = View::Page;
                        state.controls.consumed = Some(KeyCode::Enter);
                        return Ok(Start::Navigate);
                    }
                    Edit::Cancel => state.controls.address = None,
                    Edit::None | Edit::Redraw => {}
                }
            }
            _ => {}
        }
    }
    Err(Error::EventLimit)
}
