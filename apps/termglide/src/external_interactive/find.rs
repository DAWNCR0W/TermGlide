//! Page search is a terminal-owned field. The browser scrolls to a rendered
//! range but its focus, selection and styles are left untouched.
use std::io::{self, Write};

use serde::Deserialize;
use serde_json::json;
use tg_network::{CdpError, CdpTargetSession};
use tg_terminal::{
    Attributes, CellWidth, Color, InputEvent, KeyCode, KeyEventKind, Modifiers, RgbaSurface,
    Surface, SurfaceError,
};
use unicode_width::UnicodeWidthStr;

use super::controls::Action;
use super::{
    ExternalInteractiveError as Error, ExternalInteractiveState as State, PageOverlay,
    RunningExternalEngine as Engine,
};
use crate::address_bar::{AddressBar, Edit};

#[derive(Deserialize)]
pub(super) struct Matches {
    count: usize,
    current: usize,
    clipped: bool,
    rects: Vec<[f64; 4]>,
    #[serde(skip)]
    needle: String,
}

impl Matches {
    fn valid(&self) -> bool {
        self.count <= 2000
            && self.current < self.count.max(1)
            && self.rects.len() <= 40
            && self.rects.iter().all(|bounds| {
                let [x, y, right, bottom] = *bounds;
                bounds.iter().all(|p| (0.0..=1.0).contains(p)) && x < right && y < bottom
            })
    }
}

#[derive(Default)]
pub(super) struct Find {
    field: AddressBar,
    pub(super) result: Option<Matches>,
    failed: bool,
}

impl Find {
    pub(super) fn draw(
        &self,
        out: &mut Vec<u8>,
        row: u16,
        columns: u16,
        ui: crate::UiLanguage,
    ) -> io::Result<()> {
        let prefix = if self.failed {
            ui.pick("Find unavailable> ", "찾기 불가> ").to_owned()
        } else if let Some(found) = &self.result {
            let number = if found.count == 0 {
                0
            } else {
                found.current + 1
            };
            let more = if found.clipped { "+" } else { "" };
            format!(
                "{} {number}/{}{more}> ",
                ui.pick("Find", "찾기"),
                found.count
            )
        } else {
            ui.pick("Find> ", "찾기> ").to_owned()
        };
        let hint = if columns >= 70 {
            ui.pick(
                " Enter Next  Up Prev  Esc Close ",
                " Enter 다음  ↑ 이전  Esc 닫기 ",
            )
        } else if columns >= 42 {
            " Enter  Esc "
        } else {
            ""
        };
        let width = columns - hint.width() as u16;
        self.field.draw_prompt(out, row, width, &prefix)?;
        if !hint.is_empty() && row > 0 {
            write!(out, "\x1b[{row};{}H\x1b[7m{hint}\x1b[0m", width + 1)?;
        }
        Ok(())
    }

    pub(super) async fn seek(
        &mut self,
        page: &mut CdpTargetSession<'_>,
        delta: i32,
    ) -> Result<(), CdpError> {
        self.failed = false;
        let previous = self.result.take();
        let query = self.field.text().trim();
        if query.is_empty() {
            return Ok(());
        }
        let index = match previous {
            Some(matches) if matches.count > 0 => matches.current as i32 + delta,
            _ if delta < 0 => -1,
            _ => 0,
        };
        let value = crate::isolated::call(
            page,
            include_str!("find.js"),
            json!({"query":query,"index":index}),
        )
        .await;
        match value {
            Ok(value) => {
                self.result = serde_json::from_value::<Matches>(value)
                    .ok()
                    .filter(Matches::valid);
                self.failed = self.result.is_none();
                if let Some(result) = &mut self.result {
                    result.needle = compact(query);
                }
            }
            Err(CdpError::Protocol(_) | CdpError::InvalidResponse(_) | CdpError::Timeout) => {
                self.failed = true
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

impl State {
    pub(super) fn start_find(&mut self) -> Action {
        self.controls.address = None;
        self.controls.notice = None;
        self.find = Some(Find::default());
        Action::Controls
    }

    pub(super) async fn find_input(
        &mut self,
        engine: &mut Engine,
        input: &InputEvent,
    ) -> Result<Option<Action>, Error> {
        let Some(find) = self.find.as_mut() else {
            return Ok(None);
        };
        if matches!(input, InputEvent::Key {code:KeyCode::Character('f'|'F'|'a'|'A'),modifiers,..} if *modifiers==Modifiers::CONTROL)
        {
            find.field.select_all();
            return Ok(Some(Action::Controls));
        }
        if super::tabs::is_shortcut(input)
            || matches!(input,InputEvent::Key{code:KeyCode::Character('l'|'L'),modifiers,..} if modifiers.contains(Modifiers::CONTROL))
            || matches!(
                input,
                InputEvent::Key {
                    code: KeyCode::Function(1..=3 | 6),
                    ..
                }
            )
        {
            self.find = None;
            self.last_png = None;
            return Ok(None);
        }
        if let InputEvent::Key {
            code: code @ (KeyCode::Enter | KeyCode::Down | KeyCode::Up),
            modifiers,
            kind: KeyEventKind::Press,
            ..
        } = input
        {
            let backwards = *code == KeyCode::Up || modifiers.contains(Modifiers::SHIFT);
            let mut page = engine.cdp.session(engine.target_session_id.clone())?;
            find.seek(&mut page, if backwards { -1 } else { 1 }).await?;
            self.last_png = None;
            return Ok(Some(Action::Render));
        }
        let before = find.field.text().to_owned();
        let action = match find.field.edit_limited(input, 256) {
            Edit::Cancel => {
                self.find = None;
                self.last_png = None;
                Action::Render
            }
            Edit::Redraw if before != find.field.text() => {
                find.failed = false;
                if find.result.take().is_some() {
                    self.last_png = None;
                    Action::Render
                } else {
                    Action::Controls
                }
            }
            Edit::Redraw => Action::Controls,
            Edit::None | Edit::Submit => Action::Ignore,
        };
        Ok(Some(action))
    }
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Clone, Copy)]
struct Span {
    row: u16,
    start: u16,
    end: u16,
}

// Hybrid text is centered within its browser rectangle. For proportional
// fonts and wide characters that can shift a word by several columns. Prefer
// the closest matching run of real terminal graphemes on the projected rows.
fn align(surface: &Surface, boxes: &[Span], needle: &str) -> Option<Vec<Span>> {
    if needle.is_empty() || boxes.is_empty() {
        return None;
    }
    let mut rows: Vec<_> = boxes.iter().map(|span| span.row).collect();
    rows.sort_unstable();
    rows.dedup();
    let mut text = String::new();
    let mut cells = Vec::new();
    for row in rows {
        for col in 0..surface.columns() {
            let cell = surface.get(col, row)?;
            if cell.width == CellWidth::Zero || cell.grapheme.trim().is_empty() {
                continue;
            }
            let width = if cell.width == CellWidth::Two { 2 } else { 1 };
            cells.push((
                text.len(),
                Span {
                    row,
                    start: col,
                    end: col + width,
                },
            ));
            text.extend(cell.grapheme.chars().flat_map(char::to_lowercase));
        }
    }
    let first = boxes.first()?;
    let last = boxes.last()?;
    let (score, begin, end) = text
        .match_indices(needle)
        .filter_map(|(offset, hit)| {
            let begin = cells
                .partition_point(|(i, _)| *i <= offset)
                .checked_sub(1)?;
            let end = cells.partition_point(|(i, _)| *i < offset + hit.len());
            let a = cells[begin].1;
            let b = cells[end - 1].1;
            if a.row != first.row || b.row != last.row {
                return None;
            }
            let score =
                usize::from(first.start.abs_diff(a.start)) + usize::from(last.end.abs_diff(b.end));
            Some((score, begin, end))
        })
        .min()?;
    if score > usize::from(surface.columns()) / 3 + 8 {
        return None;
    }
    let mut aligned = Vec::<Span>::new();
    for &(_, span) in &cells[begin..end] {
        if let Some(prev) = aligned.last_mut()
            && prev.row == span.row
        {
            prev.end = span.end;
        } else {
            aligned.push(span);
        }
    }
    Some(aligned)
}

impl PageOverlay for Matches {
    fn cells(&self, surface: &mut Surface, mono: bool) -> Result<(), SurfaceError> {
        let columns = surface.columns();
        let rows = surface.rows();
        let spans: Vec<_> = self
            .rects
            .iter()
            .map(|&[left, top, right, bottom]| Span {
                row: (((top + bottom) * 0.5 * f64::from(rows)) as u16).min(rows.saturating_sub(1)),
                start: (left * f64::from(columns)) as u16,
                end: (right * f64::from(columns)).ceil() as u16,
            })
            .collect();
        for Span { row, start: x, end } in align(surface, &spans, &self.needle).unwrap_or(spans) {
            let mut col = if surface
                .get(x, row)
                .is_some_and(|cell| cell.width == CellWidth::Zero)
            {
                x.saturating_sub(1)
            } else {
                x
            };
            while col < end {
                let Some(mut cell) = surface.get(col, row).cloned() else {
                    break;
                };
                let width = if cell.width == CellWidth::Two { 2 } else { 1 };
                if cell.width != CellWidth::Zero {
                    if mono {
                        cell.attributes |= Attributes::REVERSE | Attributes::UNDERLINE;
                    } else {
                        cell.foreground = Color::Rgb(19, 30, 41);
                        cell.background = Color::Rgb(255, 217, 74);
                        cell.attributes |= Attributes::BOLD;
                    }
                    surface.put_cell(col, row, cell)?;
                }
                col = col.saturating_add(width);
            }
        }
        Ok(())
    }

    fn pixels(&self, surface: &mut RgbaSurface, _: u16, _: u16) {
        let (width, height) = (surface.width() as usize, surface.height() as usize);
        let pixels = surface.pixels_mut();
        for &[left, top, right, bottom] in &self.rects {
            let x = (left * width as f64) as usize;
            let y = (top * height as f64) as usize;
            let end = (right * width as f64).ceil() as usize;
            let base = (bottom * height as f64).ceil() as usize;
            for row in y..base {
                for pixel in &mut pixels[row * width + x..row * width + end] {
                    if row + 1 == base {
                        pixel.red = 240;
                        pixel.green = 152;
                        pixel.blue = 0;
                    } else {
                        let tint = |value: u8, accent: u16| {
                            ((u16::from(value) * 3 + accent * 2) / 5) as u8
                        };
                        pixel.red = tint(pixel.red, 255);
                        pixel.green = tint(pixel.green, 217);
                        pixel.blue = tint(pixel.blue, 40);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tg_terminal::{Cell, Rgba};

    fn fixture() -> Matches {
        Matches {
            count: 2,
            current: 1,
            clipped: false,
            rects: vec![[0.55, 0.0, 0.8, 0.9]],
            needle: "부산".into(),
        }
    }

    #[test]
    fn aligns_a_shifted_rectangle_to_the_nearest_whole_wide_glyphs() -> Result<(), SurfaceError> {
        let mut surface = Surface::new(20, 1, 20)?;
        for start in [0, 9] {
            surface.put_cell(start, 0, Cell::new("부")?)?;
            surface.put_cell(start + 2, 0, Cell::new("산")?)?;
        }
        fixture().cells(&mut surface, false)?;
        surface.validate()?;
        for col in 0..20 {
            let highlighted = surface
                .get(col, 0)
                .is_some_and(|c| c.background == Color::Rgb(255, 217, 74));
            assert_eq!(highlighted, (9..13).contains(&col));
        }
        Ok(())
    }

    #[test]
    fn bounded_results_tint_only_pixels_inside_the_range() -> Result<(), SurfaceError> {
        let mut hit = fixture();
        assert!(hit.valid());
        hit.rects[0] = [0.0, 0.0, 1.1, 0.5];
        assert!(!hit.valid());
        hit.rects[0] = [0.25, 0.5, 0.75, 1.0];
        let original = Rgba {
            red: 1,
            green: 2,
            blue: 3,
            alpha: 255,
        };
        let mut image = RgbaSurface::new(4, 4, vec![original; 16])?;
        hit.pixels(&mut image, 4, 4);
        for (i, pixel) in image.pixels().iter().enumerate() {
            assert_eq!(*pixel != original, matches!(i, 9 | 10 | 13 | 14));
        }
        Ok(())
    }
}
