//! Keyboard activation of visible controls. Discovery is read-only. Resolve
//! the original live node again before dispatching any real mouse input.
mod paint;

use serde_json::{Value, json};
use tg_core::{Cancellation, SystemClock};
use tg_network::{CdpError, CdpTargetSession};
use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers};
use unicode_width::UnicodeWidthStr;
use url::Url;

use super::controls::{Action, View};
use super::{
    ExternalInteractiveError as Error, ExternalInteractiveState as State,
    RunningExternalEngine as Engine, page_rows,
};
use crate::hybrid::TextLayer;

const LETTERS: &[u8] = b"ASDFJKLGVQWERTYI";
const MAX_HINTS: usize = 200;

struct Mark {
    index: usize,
    x: u16,
    y: u16,
    code: String,
    description: String,
    origin: Option<String>,
}

pub(super) struct Hints {
    object_id: String,
    marks: Vec<Mark>,
    prefix: Option<u8>,
    selected: Option<usize>,
    // Keep the annotated scene still while the user chooses a target.
    pub(super) frame: Option<(String, Option<TextLayer>)>,
}

enum Key {
    Ignore,
    Close,
    Pass,
    Redraw,
    Activate(usize, bool),
}

fn layout(positions: &[Value], columns: u16, rows: u16) -> Vec<Mark> {
    if columns < 4 || rows == 0 {
        return Vec::new();
    }
    let double = positions.len() > LETTERS.len();
    let width = if double { 4 } else { 3 };
    let mut marks = Vec::<Mark>::new();
    let mut occupied = Vec::<(u16, u16)>::new();
    for (index, pair) in positions.iter().take(MAX_HINTS).enumerate() {
        let (Some(left), Some(middle)) = (pair[0].as_f64(), pair[1].as_f64()) else {
            continue;
        };
        if !(0.0..1.0).contains(&left) || !(0.0..1.0).contains(&middle) {
            continue;
        }
        let x = (left * f64::from(columns)) as u16;
        let y = (middle * f64::from(rows)) as u16;
        let end = pair[2]
            .as_f64()
            .filter(|n| (left..=1.0).contains(n))
            .unwrap_or(left);
        let right = (end * f64::from(columns)).ceil() as u16;
        let before = x.saturating_sub(width);
        // A badge floating over the previous button in a tight row looks
        // like it belongs to the wrong target. Prefer the inside edge then.
        let inside = right.saturating_sub(x) >= width * 2
            && (x < width
                || occupied
                    .iter()
                    .any(|&(row, edge)| row == y && edge > before));
        occupied.push((y, right));
        let Some(x) = [
            if inside { x } else { before },
            if inside { before } else { x },
            x.saturating_add(1),
            x.saturating_sub(width + 1),
        ]
        .into_iter()
        .map(|candidate| candidate.min(columns - width))
        .find(|&candidate| {
            marks
                .iter()
                .all(|m| m.y != y || m.x.abs_diff(candidate) >= width)
        }) else {
            continue;
        };
        let mut code = String::new();
        if double {
            code.push(LETTERS[marks.len() / LETTERS.len()] as char);
        }
        code.push(LETTERS[marks.len() % LETTERS.len()] as char);
        let description = super::tab_ui::clean(pair[3].as_str().unwrap_or_default());
        let origin = pair[4]
            .as_str()
            .filter(|s| s.len() <= 512)
            .and_then(|s| Url::parse(s).ok())
            .filter(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .map(|url| url.origin().ascii_serialization());
        marks.push(Mark {
            index,
            x,
            y,
            code,
            description,
            origin,
        });
    }
    marks
}

async fn release(page: &mut CdpTargetSession<'_>, object_id: &str) {
    // A navigation may have already destroyed the world and its references.
    let _ = page
        .send("Runtime.releaseObject", json!({"objectId":object_id}))
        .await;
}

impl Hints {
    async fn open(
        page: &mut CdpTargetSession<'_>,
        columns: u16,
        rows: u16,
    ) -> Result<Option<Self>, CdpError> {
        let object =
            crate::isolated::evaluate(page, include_str!("hints/collect.js"), false).await?;
        let id = object["objectId"]
            .as_str()
            .ok_or(CdpError::InvalidResponse("hint collection"))?;
        let reply = page
            .send(
                "Runtime.callFunctionOn",
                json!({
                    "objectId":id, "functionDeclaration":"function(){return this.positions}",
                    "silent":true, "returnByValue":true
                }),
            )
            .await;
        let marks = reply
            .as_ref()
            .ok()
            .and_then(|r| r.result["result"]["value"].as_array())
            .map(|entries| layout(entries, columns, rows))
            .unwrap_or_default();
        if marks.is_empty() {
            release(page, id).await;
            reply?;
            return Ok(None);
        }
        Ok(Some(Self {
            object_id: id.to_owned(),
            marks,
            prefix: None,
            selected: None,
            frame: None,
        }))
    }

    fn visible(&self, mark: &Mark) -> bool {
        self.prefix
            .is_none_or(|key| mark.code.as_bytes().first() == Some(&key))
    }

    pub(super) fn status(&self, columns: u16, language: crate::UiLanguage) -> String {
        if let Some(mark) = self.selected.and_then(|n| self.marks.get(n)) {
            let suffix = if mark.origin.is_some() && columns >= 80 {
                language.pick(
                    "  Enter Click  Alt-Enter New tab  Esc",
                    "  Enter 클릭  Alt-Enter 새 탭  Esc",
                )
            } else {
                language.pick("  Enter Click  Esc", "  Enter 클릭  Esc")
            };
            let mut line = format!(" {}  {}  ", language.pick("Hints", "표식"), mark.code);
            let room = usize::from(columns).saturating_sub(suffix.width());
            if let Some(origin) = &mark.origin
                && line.width() + origin.len() + 2 <= room
            {
                line.push_str(origin);
                line.push_str("  ");
            }
            line.push_str(&super::tab_ui::fit(
                &mark.description,
                room.saturating_sub(line.width()),
            ));
            line.push_str(suffix);
            line
        } else {
            let key = self.prefix.map_or_else(
                || self.marks.len().to_string(),
                |letter| format!("{}_", letter as char),
            );
            if language == crate::UiLanguage::Ko {
                format!(" 표식  {key}  글자 입력  Tab 선택  Esc 취소  Ctrl-C 종료 ")
            } else {
                format!(" Hints  {key}  Type a label  Tab Select  Esc Cancel  Ctrl-C Quit ")
            }
        }
    }

    fn input(&mut self, input: &InputEvent) -> Key {
        let InputEvent::Key {
            code,
            kind,
            modifiers,
            ..
        } = input
        else {
            return match input {
                InputEvent::Mouse { .. } | InputEvent::Focus(false) => Key::Close,
                _ => Key::Ignore,
            };
        };
        if *kind != KeyEventKind::Press {
            return Key::Ignore;
        }
        if modifiers.contains(Modifiers::CONTROL) {
            return if matches!(
                code,
                KeyCode::Character(
                    'n' | 'N'
                        | 'p'
                        | 'P'
                        | 'w'
                        | 'W'
                        | 'k'
                        | 'K'
                        | 't'
                        | 'T'
                        | 'l'
                        | 'L'
                        | 'r'
                        | 'R'
                        | 'f'
                        | 'F'
                ) | KeyCode::Tab
                    | KeyCode::PageUp
                    | KeyCode::PageDown
            ) {
                Key::Pass
            } else {
                Key::Ignore
            };
        }
        if modifiers.intersects(Modifiers::SUPER | Modifiers::HYPER | Modifiers::META) {
            return Key::Ignore;
        }
        if modifiers.contains(Modifiers::ALT)
            && matches!(code, KeyCode::Character('0'..='9' | 'u' | 'U'))
        {
            return Key::Pass;
        }
        let new_tab = modifiers.contains(Modifiers::ALT);
        match code {
            KeyCode::Escape | KeyCode::Function(6) => Key::Close,
            KeyCode::Backspace => {
                self.prefix = None;
                self.selected = None;
                Key::Redraw
            }
            KeyCode::Tab => {
                let reverse = modifiers.contains(Modifiers::SHIFT);
                let count = self.marks.len();
                let start = self.selected.unwrap_or(if reverse { 0 } else { count - 1 });
                self.selected = (1..=count)
                    .map(|step| {
                        if reverse {
                            (start + count - step) % count
                        } else {
                            (start + step) % count
                        }
                    })
                    .find(|&i| self.visible(&self.marks[i]));
                Key::Redraw
            }
            KeyCode::Enter => self
                .selected
                .map_or(Key::Ignore, |i| Key::Activate(self.marks[i].index, new_tab)),
            KeyCode::Character(ch) if ch.is_ascii_alphabetic() => {
                let letter = ch.to_ascii_uppercase() as u8;
                let offset = usize::from(self.prefix.is_some());
                for mark in &self.marks {
                    if self.visible(mark) && mark.code.as_bytes().get(offset) == Some(&letter) {
                        if mark.code.len() == offset + 1 {
                            return Key::Activate(mark.index, new_tab);
                        }
                        self.prefix = Some(letter);
                        self.selected = None;
                        return Key::Redraw;
                    }
                }
                Key::Ignore
            }
            _ => Key::Ignore,
        }
    }
}

impl State {
    pub(super) async fn open_hints(&mut self, engine: &mut Engine) -> Result<Action, Error> {
        self.controls.address = None;
        self.controls.show(View::Page);
        self.controls.notice = None;
        engine.stop_feed().await?;
        let mut page = engine.cdp.session(engine.target_session_id.clone())?;
        self.last_png = None;
        match Hints::open(&mut page, self.columns, page_rows(self.rows)).await {
            Ok(Some(hints)) => self.hints = Some(hints),
            Ok(None) => self.controls.notice = Some("No visible controls"),
            Err(CdpError::Protocol(_) | CdpError::InvalidResponse(_)) => {
                self.controls.notice = Some("Hints unavailable")
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Action::Render)
    }

    pub(super) async fn cancel_hints(&mut self, engine: &mut Engine) -> Result<(), Error> {
        if let Some(hints) = self.hints.take() {
            let mut page = engine.cdp.session(engine.target_session_id.clone())?;
            release(&mut page, &hints.object_id).await;
            self.last_png = None;
        }
        Ok(())
    }

    pub(super) async fn hint_input(
        &mut self,
        engine: &mut Engine,
        input: &InputEvent,
        cancel: &Cancellation,
        clock: &SystemClock,
    ) -> Result<Option<Action>, Error> {
        let Some(hints) = self.hints.as_mut() else {
            return Ok(None);
        };
        let (index, new_tab) = match hints.input(input) {
            Key::Close => {
                self.cancel_hints(engine).await?;
                return Ok(Some(Action::Render));
            }
            Key::Pass => {
                self.cancel_hints(engine).await?;
                return Ok(None);
            }
            Key::Ignore => return Ok(Some(Action::Ignore)),
            Key::Redraw => return Ok(Some(Action::Render)),
            Key::Activate(i, open) => (i, open),
        };
        let mut page = engine.cdp.session(engine.target_session_id.clone())?;
        let resolved = page
            .send(
                "Runtime.callFunctionOn",
                json!({
                    "objectId":hints.object_id,
                    "functionDeclaration":"function(i){return this.resolve(i)}",
                    "arguments":[{"value":index}], "silent":true, "returnByValue":true
                }),
            )
            .await;
        let value = match resolved {
            Ok(reply) => reply.result,
            Err(CdpError::Protocol(_)) => Value::Null,
            Err(error) => return Err(error.into()),
        };
        let destination = &value["result"]["value"];
        let mut open = None;
        if let (Some(x), Some(y)) = (destination["x"].as_f64(), destination["y"].as_f64())
            && (0.0..f64::from(self.viewport.width())).contains(&x)
            && (0.0..f64::from(self.viewport.height())).contains(&y)
        {
            if new_tab {
                open = destination["url"]
                    .as_str()
                    .filter(|s| s.len() <= 8192)
                    .and_then(|s| Url::parse(s).ok())
                    .filter(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.username().is_empty()
                            && url.password().is_none()
                    });
                if open.is_none() {
                    self.controls.notice = Some("Only web links can open in another tab");
                }
            } else {
                // Do not retry input after a navigation or a disconnected target.
                match page.mouse_click(x, y).await {
                    Ok(()) => {}
                    Err(CdpError::Protocol(_)) => {
                        self.controls.notice = Some("Control unavailable")
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        } else {
            self.controls.notice = Some("Page changed. Press h to try again");
        }
        self.cancel_hints(engine).await?;
        if let Some(url) = open {
            return Ok(Some(self.new_tab(engine, url, cancel, clock).await?));
        }
        Ok(Some(Action::Render))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_interactive::PageOverlay;
    use std::collections::HashSet;
    use tg_terminal::{Cell, Rgba, RgbaSurface, Surface, SurfaceError};

    fn session(marks: Vec<Mark>) -> Hints {
        Hints {
            object_id: String::new(),
            marks,
            prefix: None,
            selected: None,
            frame: None,
        }
    }

    fn press(ch: char) -> InputEvent {
        InputEvent::Key {
            code: KeyCode::Character(ch),
            kind: KeyEventKind::Press,
            modifiers: Modifiers::empty(),
            text: None,
            shifted_key: None,
            base_layout_key: None,
        }
    }

    #[test]
    fn every_label_is_distinct_in_minimum_sized_cells() -> Result<(), SurfaceError> {
        for (cell_width, cell_height) in [(2_u32, 4_u32), (8, 4), (8, 16)] {
            let mut seen = HashSet::new();
            for &first in LETTERS {
                for &second in LETTERS {
                    let mark = Mark {
                        index: 0,
                        x: 0,
                        y: 0,
                        code: format!("{}{}", first as char, second as char),
                        description: String::new(),
                        origin: None,
                    };
                    let width = cell_width * 4;
                    let mut image = RgbaSurface::new(
                        width,
                        cell_height,
                        vec![Rgba::TRANSPARENT; (width * cell_height) as usize],
                    )?;
                    session(vec![mark]).pixels(&mut image, 4, 1);
                    let signature: Vec<_> = image.pixels().iter().map(|p| p.red).collect();
                    assert!(seen.insert(signature));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn preview_uses_a_complete_origin_and_cleans_untrusted_descriptions() {
        let mut hints = session(layout(
            &[json!([
                0.1,
                0.2,
                0.4,
                "다음\u{202e}\x1b[2J",
                "https://example.org/private?value=3"
            ])],
            80,
            24,
        ));
        hints.selected = Some(0);
        let status = hints.status(110, crate::UiLanguage::En);
        assert!(status.contains("https://example.org"));
        assert!(status.contains("다음"));
        assert!(!status.contains("private"));
        assert!(!status.contains(['\x1b', '\u{202e}']));
        assert!(!hints.status(35, crate::UiLanguage::En).contains("https://"));
    }

    #[test]
    fn labels_have_unique_fixed_width_codes_and_never_overlap() {
        let data: Vec<_> = (0..300)
            .map(|i| {
                json!([
                    (i % 20) as f64 / 20.0,
                    (i / 20) as f64 / 16.0,
                    ((i % 20) + 1) as f64 / 20.0
                ])
            })
            .collect();
        for width in [1, 3, 4, 10, 20, 48, 120, 320] {
            let marks = layout(&data, width, 16);
            let mut labels = HashSet::new();
            let mut cells = HashSet::new();
            if width >= 120 {
                assert_eq!(marks.len(), MAX_HINTS);
            }
            for mark in marks {
                assert_eq!(mark.code.len(), 2);
                assert!(labels.insert(mark.code));
                assert!(mark.x + 4 <= width && mark.y < 16);
                for x in mark.x..mark.x + 4 {
                    assert!(cells.insert((x, mark.y)));
                }
            }
        }
    }

    #[test]
    fn input_requires_complete_codes_and_does_not_forward_unknown_or_pasted_keys() {
        let data: Vec<_> = (0..24)
            .map(|i| json!([0.3, i as f64 / 32.0, 0.8]))
            .collect();
        let mut hints = session(layout(&data, 70, 32));
        assert!(matches!(
            hints.input(&InputEvent::Paste("sa".into())),
            Key::Ignore
        ));
        assert!(matches!(hints.input(&press('h')), Key::Ignore));
        assert!(matches!(hints.input(&press('s')), Key::Redraw));
        assert!(matches!(hints.input(&press('a')), Key::Activate(16, false)));
    }

    #[test]
    fn invalid_positions_are_skipped_and_wide_text_cells_remain_valid() -> Result<(), SurfaceError>
    {
        let data = [
            json!([-1.0, 0.2]),
            Value::Null,
            json!([0.4, 1.0]),
            json!([0.5, 0.3, 0.6]),
        ];
        let hints = session(layout(&data, 12, 2));
        assert_eq!(hints.marks.len(), 1);
        assert_eq!(hints.marks[0].index, 3);
        let mut surface = Surface::new(12, 2, 24)?;
        surface.put_cell(2, 0, Cell::new("한")?)?;
        hints.cells(&mut surface, false)?;
        surface.validate()?;
        let mut image = RgbaSurface::new(120, 40, vec![Rgba::TRANSPARENT; 120 * 40])?;
        hints.pixels(&mut image, 12, 2);
        assert!(
            image
                .pixels()
                .iter()
                .any(|p| p.alpha == 255 && p.red == 255)
        );
        Ok(())
    }
}
