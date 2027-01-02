//! Build an outline only from headings that occur in the bounded snapshot.
//! Retain byte ranges, not layout coordinates, so reflow cannot invalidate one.
use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;

use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers, MouseButton};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{Reader, sanitize};

pub(super) struct Heading {
    pub(super) range: Range<usize>,
    level: u8,
}

impl Reader {
    pub(crate) fn set_headings(&mut self, labels: &[(u8, String)]) {
        self.headings.clear();
        self.outline = None;
        if labels.is_empty() {
            return;
        }
        // Match whole lines in document order. Missing or clipped headings
        // must not hide subsequent sections or create phantom destinations.
        let mut candidates = HashMap::new();
        for (_, label) in labels {
            let name = sanitize(label);
            if !name.is_empty() {
                candidates.insert(name, Vec::new());
            }
        }
        let mut offset = 0;
        for line in self.text.split('\n') {
            if let Some(list) = candidates.get_mut(line) {
                list.push(offset);
            }
            offset += line.len() + 1;
        }
        let mut next = 0;
        for (level, label) in labels {
            let name = sanitize(label);
            let Some(list) = candidates.get(&name) else {
                continue;
            };
            let Some(&start) = list.get(list.partition_point(|&start| start < next)) else {
                continue;
            };
            next = start + name.len();
            self.headings.push(Heading {
                range: start..next,
                level: (*level).clamp(1, 6),
            });
        }
    }

    fn first_heading(&self, selected: usize) -> usize {
        selected
            .saturating_sub(self.rows / 2)
            .min(self.headings.len().saturating_sub(self.rows))
    }

    pub(super) fn outline_input(&mut self, input: &InputEvent) -> bool {
        let Some(selected) = self.outline else {
            if self.headings.is_empty() {
                return false;
            }
            let InputEvent::Key {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                ..
            } = input
            else {
                return false;
            };
            if !(*modifiers - Modifiers::SHIFT).is_empty() {
                return false;
            }
            let start = self.lines[self.top].start;
            match code {
                KeyCode::Character('o') => {
                    self.outline = Some(
                        self.headings
                            .partition_point(|h| h.range.start <= start)
                            .saturating_sub(1),
                    );
                }
                KeyCode::Tab => {
                    let previous = modifiers.contains(Modifiers::SHIFT);
                    let index = if previous {
                        self.headings
                            .partition_point(|h| h.range.start < start)
                            .saturating_sub(1)
                    } else {
                        self.headings
                            .partition_point(|h| h.range.start <= start)
                            .min(self.headings.len() - 1)
                    };
                    self.top = self
                        .line_at(self.headings[index].range.start)
                        .min(self.last_top());
                }
                _ => return false,
            }
            return true;
        };
        let last = self.headings.len() - 1;
        let page = self.rows.saturating_sub(1).max(1);
        let next = match input {
            InputEvent::Key {
                code,
                modifiers,
                kind,
                ..
            } if *kind != KeyEventKind::Release => match code {
                KeyCode::Up | KeyCode::Character('k') => selected.saturating_sub(1),
                KeyCode::Tab if modifiers.contains(Modifiers::SHIFT) => selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Character('j') | KeyCode::Tab => selected + 1,
                KeyCode::PageUp => selected.saturating_sub(page),
                KeyCode::PageDown => selected + page,
                KeyCode::Home => 0,
                KeyCode::End => last,
                KeyCode::Enter => return self.jump_heading(selected),
                KeyCode::Escape | KeyCode::Character('o') => {
                    self.outline = None;
                    return true;
                }
                _ => return true,
            },
            InputEvent::Mouse {
                button: MouseButton::WheelUp,
                ..
            } => selected.saturating_sub(3),
            InputEvent::Mouse {
                button: MouseButton::WheelDown,
                ..
            } => selected + 3,
            InputEvent::Mouse {
                button: MouseButton::Left,
                row,
                pressed: true,
                ..
            } => {
                return self.jump_heading(self.first_heading(selected) + usize::from(*row));
            }
            _ => return true,
        };
        self.outline = Some(next.min(last));
        true
    }

    fn jump_heading(&mut self, index: usize) -> bool {
        if let Some(heading) = self.headings.get(index) {
            self.top = self.line_at(heading.range.start).min(self.last_top());
            self.outline = None;
        }
        true
    }

    pub(super) fn draw_outline(
        &self,
        writer: &mut (impl Write + ?Sized),
        selected: usize,
    ) -> io::Result<()> {
        let first = self.first_heading(selected);
        for row in 0..self.rows {
            write!(writer, "\x1b[{};1H\x1b[0m\x1b[2K", row + 1)?;
            let index = first + row;
            let Some(heading) = self.headings.get(index) else {
                continue;
            };
            let indent = (self.margin + 2 * usize::from(heading.level - 1)).min(self.columns / 3);
            let mut remaining = self.columns - indent;
            let title = &self.text[heading.range.clone()];
            let mut end = 0;
            for cluster in title.graphemes(true) {
                if cluster.width() > remaining {
                    break;
                }
                end += cluster.len();
                remaining -= cluster.width();
            }
            let style = if selected == index {
                "\x1b[7m"
            } else if heading.level == 1 {
                "\x1b[1m"
            } else {
                ""
            };
            write!(writer, "{:indent$}{style}{}\x1b[0m", "", &title[..end])?;
        }
        Ok(())
    }
}
