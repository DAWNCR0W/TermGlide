//! Single-line address editor. The terminal cursor is hidden, so highlight the
//! grapheme under the insertion point or a blank cell at the end of the line.

use std::io::{self, Write};
use std::ops::Range;

use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers};
use tg_url::MAX_ADDRESS_BYTES;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

const PREFIX: &str = "URL (Esc)> ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    Submit,
    Cancel,
    Redraw,
    None,
}

#[derive(Default)]
pub(crate) struct AddressBar {
    text: String,
    // Byte offset at a grapheme boundary.
    cursor: usize,
}

impl AddressBar {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn edit(&mut self, input: &InputEvent) -> Edit {
        let (code, modifiers, kind) = match input {
            InputEvent::Paste(text) => return self.paste(text),
            InputEvent::Key {
                code,
                modifiers,
                kind,
                ..
            } => (code, *modifiers, *kind),
            _ => return Edit::None,
        };
        if kind == KeyEventKind::Release {
            return Edit::None;
        }
        if modifiers
            .intersects(Modifiers::ALT | Modifiers::SUPER | Modifiers::META | Modifiers::HYPER)
        {
            return Edit::None;
        }
        if modifiers.contains(Modifiers::CONTROL) {
            return match code {
                KeyCode::Character('u' | 'U') => self.replace(0..self.text.len(), ""),
                _ => Edit::None,
            };
        }
        match code {
            KeyCode::Enter if kind == KeyEventKind::Press => Edit::Submit,
            KeyCode::Escape if kind == KeyEventKind::Press => Edit::Cancel,
            KeyCode::Home => self.move_to(0),
            KeyCode::End => self.move_to(self.text.len()),
            KeyCode::Left => self.move_to(self.previous()),
            KeyCode::Right => self.move_to(self.next()),
            KeyCode::Backspace => self.replace(self.previous()..self.cursor, ""),
            KeyCode::Delete => self.replace(self.cursor..self.next(), ""),
            KeyCode::Character(ch)
                if !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}') =>
            {
                self.replace(self.cursor..self.cursor, ch.encode_utf8(&mut [0; 4]))
            }
            _ => Edit::None,
        }
    }

    fn paste(&mut self, text: &str) -> Edit {
        // Reject oversized input as a whole so a URL never silently loses its suffix.
        if text.len() > MAX_ADDRESS_BYTES - self.text.len() {
            return Edit::None;
        }
        let mut line = String::with_capacity(text.len());
        for ch in text.chars() {
            match ch {
                '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}' => line.push(' '),
                ch if ch.is_control() => return Edit::None,
                ch => line.push(ch),
            }
        }
        self.replace(self.cursor..self.cursor, &line)
    }

    fn previous(&self) -> usize {
        GraphemeCursor::new(self.cursor, self.text.len(), true)
            .prev_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    fn next(&self) -> usize {
        GraphemeCursor::new(self.cursor, self.text.len(), true)
            .next_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(self.text.len())
    }

    fn move_to(&mut self, offset: usize) -> Edit {
        if offset == self.cursor {
            return Edit::None;
        }
        self.cursor = offset;
        Edit::Redraw
    }

    fn replace(&mut self, range: Range<usize>, value: &str) -> Edit {
        if (range.is_empty() && value.is_empty())
            || self.text.len() - range.len() + value.len() > MAX_ADDRESS_BYTES
        {
            return Edit::None;
        }
        self.cursor = range.start + value.len();
        self.text.replace_range(range, value);
        // An edit can join the surrounding clusters, e.g. by inserting a ZWJ.
        let mut cursor = GraphemeCursor::new(self.cursor, self.text.len(), true);
        if cursor.is_boundary(&self.text, 0) != Ok(true) {
            self.cursor = self.next();
        }
        Edit::Redraw
    }

    pub(crate) fn draw(
        &self,
        writer: &mut (impl Write + ?Sized),
        rows: u16,
        columns: u16,
    ) -> io::Result<()> {
        if rows == 0 || columns == 0 {
            return Ok(());
        }
        let columns = usize::from(columns);
        let (before, after) = self.text.split_at(self.cursor);
        let current = after.graphemes(true).next().unwrap_or("");
        let cursor_width = current.width().max(1);
        let prefix = if columns >= PREFIX.len() + cursor_width {
            PREFIX
        } else if columns >= 2 + cursor_width {
            "> "
        } else {
            ""
        };
        let mut available = columns - prefix.len();
        let marker = if current.width() == 0 || cursor_width > available {
            " "
        } else {
            current
        };
        available -= marker.width();

        // Preserve the nearest complete clusters on either side of the cursor.
        let mut start = before.len();
        for (index, cluster) in before.grapheme_indices(true).rev() {
            let width = cluster.width();
            if width > available {
                break;
            }
            available -= width;
            start = index;
        }
        let tail = &after[current.len()..];
        let mut end = 0;
        for cluster in tail.graphemes(true) {
            let width = cluster.width();
            if width > available {
                break;
            }
            available -= width;
            end += cluster.len();
        }
        write!(
            writer,
            "\x1b[{rows};1H\x1b[0m\x1b[2K\x1b[1m{prefix}\x1b[0m{}\x1b[7m{marker}\x1b[0m{}",
            &before[start..],
            &tail[..end],
        )?;
        writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key {
            code,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
            shifted_key: None,
            base_layout_key: None,
            text: None,
        }
    }

    #[test]
    fn edits_whole_clusters_at_the_cursor() {
        let mut bar = AddressBar::default();
        bar.edit(&InputEvent::Paste("가e\u{301}👩‍💻나".into()));
        bar.edit(&key(KeyCode::Left));
        bar.edit(&key(KeyCode::Backspace));
        assert_eq!(bar.text(), "가e\u{301}나");
        bar.edit(&key(KeyCode::Home));
        bar.edit(&key(KeyCode::Right));
        bar.edit(&key(KeyCode::Delete));
        assert_eq!(bar.text(), "가나");
        bar.edit(&key(KeyCode::Character('중')));
        bar.edit(&key(KeyCode::End));
        bar.edit(&key(KeyCode::Character('!')));
        assert_eq!(bar.text(), "가중나!");
        let clear = InputEvent::Key {
            code: KeyCode::Character('u'),
            modifiers: Modifiers::CONTROL,
            kind: KeyEventKind::Press,
            shifted_key: None,
            base_layout_key: None,
            text: None,
        };
        assert_eq!(bar.edit(&clear), Edit::Redraw);
        assert_eq!(bar.text(), "");
    }

    #[test]
    fn insertion_can_join_clusters_across_the_cursor() {
        let mut bar = AddressBar::default();
        bar.edit(&InputEvent::Paste("👩💻".into()));
        bar.edit(&key(KeyCode::Left));
        bar.edit(&key(KeyCode::Character('\u{200d}')));
        bar.edit(&key(KeyCode::Backspace));
        assert_eq!(bar.text(), "");
    }

    #[test]
    fn paste_is_bounded_and_never_submits_or_injects_controls() {
        let mut bar = AddressBar::default();
        assert_eq!(
            bar.edit(&InputEvent::Paste("한글\n검색\t어".into())),
            Edit::Redraw
        );
        assert_eq!(bar.text(), "한글 검색 어");
        for unsafe_text in ["\x1b[2J", "\u{9b}2J", "\0"] {
            assert_eq!(bar.edit(&InputEvent::Paste(unsafe_text.into())), Edit::None);
        }
        assert_eq!(bar.text(), "한글 검색 어");
        let remaining = MAX_ADDRESS_BYTES - bar.text().len();
        assert_eq!(
            bar.edit(&InputEvent::Paste("x".repeat(remaining + 1))),
            Edit::None
        );
        assert_eq!(
            bar.edit(&InputEvent::Paste("x".repeat(remaining))),
            Edit::Redraw
        );
        assert_eq!(bar.edit(&key(KeyCode::Character('x'))), Edit::None);
        assert_eq!(bar.text().len(), MAX_ADDRESS_BYTES);
    }

    #[test]
    fn only_press_submits_or_cancels() {
        let mut bar = AddressBar::default();
        assert_eq!(bar.edit(&key(KeyCode::Enter)), Edit::Submit);
        assert_eq!(bar.edit(&key(KeyCode::Escape)), Edit::Cancel);
        let release = InputEvent::Key {
            code: KeyCode::Enter,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Release,
            shifted_key: None,
            base_layout_key: None,
            text: None,
        };
        assert_eq!(bar.edit(&release), Edit::None);
    }

    #[test]
    fn narrow_rows_show_a_cursor_without_splitting_wide_characters() -> io::Result<()> {
        let mut bar = AddressBar::default();
        bar.edit(&InputEvent::Paste("한국어".into()));
        let mut output = Vec::new();
        bar.draw(&mut output, 3, 5)?;
        assert!(String::from_utf8_lossy(&output).ends_with("어\x1b[7m \x1b[0m"));
        bar.edit(&key(KeyCode::Home));
        output.clear();
        bar.draw(&mut output, 3, 2)?;
        assert!(String::from_utf8_lossy(&output).ends_with("\x1b[7m한\x1b[0m"));
        output.clear();
        bar.draw(&mut output, 3, 1)?;
        assert!(String::from_utf8_lossy(&output).ends_with("\x1b[7m \x1b[0m"));
        Ok(())
    }
}
