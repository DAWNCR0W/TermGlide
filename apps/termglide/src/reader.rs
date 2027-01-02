//! Read-only text from a single page snapshot. Byte ranges keep the original
//! reading position available when a resize changes line breaks.

use std::io::{self, Write};
use std::ops::Range;

use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers, MouseButton};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::address_bar::{AddressBar, Edit};

const MAX_BYTES: usize = 128 * 1024;
const MAX_LINE_WIDTH: usize = 88;
const MAX_QUERY_BYTES: usize = 256;

mod outline;
mod search;

use outline::Heading;
use search::Search;

/// UTF-16 positions in the rendered document, excluding whitespace.
pub(crate) struct HeadingSpan {
    pub level: u8,
    pub start: usize,
    pub end: usize,
}

pub(crate) struct Reader {
    text: String,
    lines: Vec<Range<usize>>,
    top: usize,
    columns: usize,
    rows: usize,
    margin: usize,
    prompt: Option<AddressBar>,
    search: Option<Search>,
    headings: Vec<Heading>,
    outline: Option<usize>,
}

impl Reader {
    pub(crate) fn new(text: &str, columns: u16, rows: u16) -> Self {
        let mut reader = Self {
            text: sanitize(text),
            lines: Vec::new(),
            top: 0,
            columns: 0,
            rows: 0,
            margin: 0,
            prompt: None,
            search: None,
            headings: Vec::new(),
            outline: None,
        };
        reader.resize(columns, rows);
        reader
    }

    pub(crate) fn resize(&mut self, columns: u16, rows: u16) {
        let keep_match = self
            .match_line()
            .is_some_and(|line| (self.top..self.top + self.rows).contains(&line));
        self.rows = usize::from(rows);
        let columns = usize::from(columns);
        if columns != self.columns || self.lines.is_empty() {
            let anchor = self.lines.get(self.top).map_or(0, |line| line.start);
            self.columns = columns;
            let padding = if columns >= 40 { 2 } else { 0 };
            let width = columns.saturating_sub(2 * padding).clamp(1, MAX_LINE_WIDTH);
            self.margin = columns.saturating_sub(width) / 2;
            self.lines = wrap(&self.text, width);
            self.top = self.line_at(anchor);
        }
        self.top = self.top.min(self.last_top());
        // Near the bottom of a document a match is often below the top row.
        // Keep a visible selection on-screen when the window gets shorter.
        if keep_match
            && self
                .match_line()
                .is_some_and(|line| !(self.top..self.top + self.rows).contains(&line))
        {
            self.show_match();
        }
    }

    /// Refresh from the already loaded document. Anchor the viewport to a
    /// visible line so a cookie banner or a new paragraph won't lose our place.
    pub(crate) fn refresh(&mut self, text: &str, headings: &[HeadingSpan]) {
        let fresh = sanitize(text);
        let old = self.lines[self.top].start;
        let start = self
            .lines
            .iter()
            .skip(self.top)
            .take(self.rows.max(1))
            .find(|range| !range.is_empty())
            .and_then(|range| {
                let label = &self.text[range.clone()];
                let middle = fresh.ceil_char_boundary(range.start.min(fresh.len()));
                let end = fresh.floor_char_boundary(range.end.min(fresh.len()));
                // Search from both sides to keep overlapping occurrences,
                // including the original offset in a repeated run.
                let before = fresh[..end].rfind(label);
                let after = fresh[middle..].find(label).map(|i| i + middle);
                before
                    .into_iter()
                    .chain(after)
                    .min_by_key(|offset| offset.abs_diff(range.start))
                    .map(|offset| offset.saturating_sub(range.start - old))
            })
            .unwrap_or(old.min(fresh.len()));
        self.text = fresh;
        self.prompt = None;
        let search = self.search.take();
        self.lines.clear();
        self.resize(self.columns as u16, self.rows as u16);
        self.top = self.line_at(start).min(self.last_top());
        self.set_headings(headings);
        if let Some(previous) = search {
            let anchor = previous.selected().map_or(start, |hit| {
                start.saturating_add(hit.start).saturating_sub(old)
            });
            let mut current = Search::new(&self.text, previous.query, start);
            if let Some((index, _)) = current
                .matches
                .iter()
                .enumerate()
                .min_by_key(|(_, hit)| hit.start.abs_diff(anchor))
            {
                current.current = index;
            }
            self.search = Some(current);
        }
    }

    pub(crate) fn jump_to_article(&mut self, anchor: &str) {
        let prefix = sanitize(anchor);
        if !prefix.is_empty()
            && let Some(offset) = self.text.find(&prefix)
        {
            self.top = self.line_at(offset).min(self.last_top());
        }
    }

    fn last_top(&self) -> usize {
        self.lines.len().saturating_sub(self.rows.max(1))
    }

    fn line_at(&self, offset: usize) -> usize {
        self.lines
            .partition_point(|line| line.start <= offset)
            .saturating_sub(1)
    }

    pub(crate) fn start_search(&mut self) {
        self.outline = None;
        self.prompt = Some(AddressBar::default());
    }

    pub(crate) fn handle_input(&mut self, input: &InputEvent) -> bool {
        if let Some(prompt) = &mut self.prompt {
            match prompt.edit_limited(input, MAX_QUERY_BYTES) {
                Edit::Submit => {
                    let query = sanitize(prompt.text());
                    self.prompt = None;
                    self.find(&query);
                }
                Edit::Cancel => self.prompt = None,
                Edit::Redraw | Edit::None => {}
            }
            return true;
        }
        if self.outline_input(input) {
            return true;
        }
        if let InputEvent::Key {
            code: KeyCode::Character(ch),
            modifiers,
            kind,
            ..
        } = input
            && *kind != KeyEventKind::Release
            && !modifiers.intersects(
                Modifiers::CONTROL
                    | Modifiers::ALT
                    | Modifiers::SUPER
                    | Modifiers::META
                    | Modifiers::HYPER,
            )
        {
            match ch {
                '/' => {
                    self.start_search();
                    return true;
                }
                'n' | 'N' => {
                    if let Some(search) = &mut self.search
                        && !search.matches.is_empty()
                    {
                        search.step(*ch == 'N' || modifiers.contains(Modifiers::SHIFT));
                        self.show_match();
                    }
                    return true;
                }
                _ => {}
            }
        }
        self.scroll(input)
    }

    fn find(&mut self, query: &str) {
        if query.is_empty() {
            self.search = None;
            return;
        }
        self.search = Some(Search::new(
            &self.text,
            query.to_owned(),
            self.lines[self.top].start,
        ));
        self.show_match();
    }

    fn match_line(&self) -> Option<usize> {
        self.search
            .as_ref()?
            .selected()
            .map(|hit| self.line_at(hit.start))
    }

    fn show_match(&mut self) {
        if let Some(line) = self.match_line() {
            self.top = line.min(self.last_top());
        }
    }

    fn scroll(&mut self, input: &InputEvent) -> bool {
        let page = self.rows.saturating_sub(1).max(1);
        let next = match input {
            InputEvent::Key {
                code,
                modifiers,
                kind,
                ..
            } => {
                if *kind == KeyEventKind::Release {
                    return false;
                }
                match code {
                    KeyCode::Up | KeyCode::Character('k') => self.top.saturating_sub(1),
                    KeyCode::Down | KeyCode::Character('j') => self.top + 1,
                    KeyCode::Left | KeyCode::PageUp => self.top.saturating_sub(page),
                    KeyCode::Character(' ') if modifiers.contains(Modifiers::SHIFT) => {
                        self.top.saturating_sub(page)
                    }
                    KeyCode::Right | KeyCode::PageDown | KeyCode::Character(' ') => self.top + page,
                    KeyCode::Home => 0,
                    KeyCode::End => self.last_top(),
                    _ => return false,
                }
            }
            InputEvent::Mouse {
                button: MouseButton::WheelUp,
                ..
            } => self.top.saturating_sub(3),
            InputEvent::Mouse {
                button: MouseButton::WheelDown,
                ..
            } => self.top + 3,
            _ => return false,
        };
        self.top = next.min(self.last_top());
        true
    }

    pub(crate) fn draw(&self, writer: &mut (impl Write + ?Sized)) -> io::Result<()> {
        if let Some(selected) = self.outline {
            return self.draw_outline(writer, selected);
        }
        let highlight = self.search.as_ref().and_then(Search::selected);
        for row in 0..self.rows {
            write!(writer, "\x1b[{};1H\x1b[0m\x1b[2K", row + 1)?;
            if let Some(range) = self.lines.get(self.top + row).filter(|_| self.columns > 0) {
                let line = &self.text[range.clone()];
                write!(writer, "{:width$}", "", width = self.margin)?;
                if line.width() > self.columns - 2 * self.margin {
                    writer.write_all(b"?")?;
                    continue;
                }
                let index = self
                    .headings
                    .partition_point(|h| h.range.end <= range.start);
                let heading = self
                    .headings
                    .get(index)
                    .is_some_and(|h| h.range.start < range.end);
                if heading {
                    writer.write_all(b"\x1b[1m")?;
                }
                if let Some(hit) = highlight
                    .filter(|h| !range.is_empty() && h.start < range.end && range.start < h.end)
                {
                    let start = hit.start.saturating_sub(range.start);
                    let end = hit.end.min(range.end) - range.start;
                    write!(
                        writer,
                        "{}\x1b[7m{}\x1b[0m{}{}",
                        &line[..start],
                        &line[start..end],
                        if heading { "\x1b[1m" } else { "" },
                        &line[end..]
                    )?;
                } else {
                    writer.write_all(line.as_bytes())?;
                }
                if heading {
                    writer.write_all(b"\x1b[0m")?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn status(&self, language: crate::UiLanguage) -> String {
        if language == crate::UiLanguage::Ko {
            if let Some(index) = self.outline {
                return format!(
                    "목차 {}/{}  Enter 이동  Esc 뒤로  방향키  PgUp/PgDn  Ctrl-C 종료",
                    index + 1,
                    self.headings.len()
                );
            }
            if let Some(prompt) = &self.prompt {
                return format!(
                    "찾기 /{}  Enter 이동  Esc 취소  Ctrl-C 종료",
                    sanitize(prompt.text())
                );
            }
            if let Some(search) = &self.search {
                if search.matches.is_empty() {
                    return "검색 결과 없음  / 찾기  r/Esc 뒤로  Ctrl-C 종료".into();
                }
                return format!(
                    "검색 {}/{}  n/N 다음/이전  / 찾기  r/Esc 뒤로  Ctrl-C 종료",
                    search.current + 1,
                    search.matches.len()
                );
            }
        }
        if let Some(index) = self.outline {
            return format!(
                "Outline {}/{}  Enter Jump  Esc Back  Arrows  PgUp/PgDn  Ctrl-C Quit",
                index + 1,
                self.headings.len()
            );
        }
        if let Some(prompt) = &self.prompt {
            let query = sanitize(prompt.text());
            return format!("Find /{query}  Enter Jump  Esc Cancel  Ctrl-C Quit");
        }
        if let Some(search) = &self.search {
            if search.matches.is_empty() {
                return "No matches  / Find  r/Esc Back  Ctrl-C Quit".to_owned();
            }
            return format!(
                "Match {}/{}  n/N Next/Prev  / Find  r/Esc Back  Ctrl-C Quit",
                search.current + 1,
                search.matches.len()
            );
        }
        let sections = if self.headings.is_empty() {
            ""
        } else {
            language.pick("o Outline  ", "o 목차  ")
        };
        let total = self.lines.len();
        let end = (self.top + self.rows).min(total);
        let percent = if total == 0 { 100 } else { end * 100 / total };
        if language == crate::UiLanguage::Ko {
            return format!(
                "읽기 {percent}%  {end}/{total}  / 찾기  {sections}r/Esc 뒤로  Ctrl-C 종료  Ctrl-R 갱신  j/k 스크롤"
            );
        }
        format!(
            "Read {percent}%  {end}/{total}  / Find  {sections}r/Esc Back  Ctrl-C Quit  Ctrl-R Refresh  j/k Scroll"
        )
    }
}

fn sanitize(input: &str) -> String {
    let input = &input[..input.floor_char_boundary(MAX_BYTES)];
    let mut text = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' | '\u{2028}' | '\u{2029}' => {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                if text.ends_with(' ') {
                    text.pop();
                }
                if !text.is_empty() && !text.ends_with("\n\n") {
                    text.push('\n');
                }
            }
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}' => {}
            c if c == '\t' || (!c.is_control() && c.is_whitespace()) => {
                if !text.is_empty() && !text.ends_with([' ', '\n']) {
                    text.push(' ');
                }
            }
            c if !c.is_control() => text.push(c),
            _ => {}
        }
    }
    text.truncate(text.trim_end().len());
    text
}

fn wrap(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for paragraph in text.split('\n') {
        let mut rest = paragraph;
        if rest.is_empty() {
            lines.push(start..start);
        }
        while !rest.is_empty() {
            let mut used = 0;
            let mut last_space = None;
            let mut end = rest.len();
            for (index, cluster) in rest.grapheme_indices(true) {
                if cluster == " " {
                    last_space = Some(index);
                }
                let cells = cluster.width();
                if used + cells > width {
                    // Prefer a word break. Long words and CJK text can still
                    // wrap between whole graphemes on a narrow screen.
                    end = last_space.unwrap_or(index);
                    if end == 0 {
                        end = cluster.len();
                    }
                    break;
                }
                used += cells;
            }
            lines.push(start..start + end);
            let tail = &rest[end..];
            rest = tail.strip_prefix(' ').unwrap_or(tail);
            start += end + tail.len() - rest.len();
        }
        start += 1;
    }
    lines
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
    fn search_wraps_and_keeps_the_selected_match_after_resize() -> io::Result<()> {
        let mut reader = Reader::new("intro\n한글 A\nmore\n한글 a", 12, 1);
        assert!(reader.handle_input(&key(KeyCode::Character('/'))));
        assert!(reader.handle_input(&InputEvent::Paste("한글 a".into())));
        assert!(reader.handle_input(&key(KeyCode::Enter)));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Match 1/2")
        );
        let mut output = Vec::new();
        reader.draw(&mut output)?;
        assert!(String::from_utf8_lossy(&output).contains("\x1b[7m한글 A\x1b[0m"));
        assert!(reader.handle_input(&key(KeyCode::Character('N'))));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Match 2/2")
        );
        reader.resize(4, 1);
        output.clear();
        reader.draw(&mut output)?;
        assert!(String::from_utf8_lossy(&output).contains("\x1b[7m한글\x1b[0m"));
        assert!(reader.handle_input(&key(KeyCode::Character('n'))));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Match 1/2")
        );
        Ok(())
    }

    #[test]
    fn search_selects_only_the_chosen_occurrence_and_spans_wrapped_lines() -> io::Result<()> {
        let mut reader = Reader::new("prefix aBc abc suffix", 31, 3);
        reader.find("abc");
        reader.handle_input(&key(KeyCode::Character('n')));
        let mut output = Vec::new();
        reader.draw(&mut output)?;
        assert!(String::from_utf8_lossy(&output).contains("prefix aBc \x1b[7mabc\x1b[0m suffix"));
        reader.find("abc abc");
        reader.resize(6, 3);
        output.clear();
        reader.draw(&mut output)?;
        let drawn = String::from_utf8_lossy(&output);
        assert!(drawn.contains("\x1b[7maBc\x1b[0m"));
        assert!(drawn.contains("\x1b[7mabc\x1b[0m"));
        Ok(())
    }

    #[test]
    fn outline_uses_rendered_offsets_and_reflows_before_jumping() -> io::Result<()> {
        let mut reader = Reader::new("Intro\nSee Part here\nPart\nbody\nPart\nlast", 25, 2);
        reader.set_headings(&[
            HeadingSpan {
                level: 1,
                start: 0,
                end: 5,
            },
            HeadingSpan {
                level: 2,
                start: 16,
                end: 20,
            },
            HeadingSpan {
                level: 2,
                start: 24,
                end: 28,
            },
            HeadingSpan {
                level: 3,
                start: 60,
                end: 65,
            },
        ]);
        reader.handle_input(&key(KeyCode::Character('o')));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Outline 1/3")
        );
        reader.handle_input(&key(KeyCode::End));
        reader.resize(6, 2);
        let mut output = Vec::new();
        reader.draw(&mut output)?;
        assert!(String::from_utf8_lossy(&output).contains("\x1b[7mPart\x1b[0m"));
        reader.handle_input(&key(KeyCode::Enter));
        assert_eq!(
            reader.lines[reader.top].start,
            reader.text.rfind("Part").unwrap_or_default()
        );
        reader.handle_input(&key(KeyCode::Home));
        reader.handle_input(&key(KeyCode::Tab));
        assert_eq!(
            reader.lines[reader.top].start,
            reader.text.find("\nPart").unwrap_or_default() + 1
        );
        reader.handle_input(&key(KeyCode::Character('o')));
        reader.handle_input(&key(KeyCode::Escape));
        assert!(reader.outline.is_none());
        Ok(())
    }

    #[test]
    fn outline_skips_an_identical_navigation_label_and_keeps_multiline_headings() -> io::Result<()>
    {
        let mut reader = Reader::new("🚃 Title\nnav\nTitle\ncontinued\nlast", 26, 2);
        reader.set_headings(&[HeadingSpan {
            level: 1,
            start: 10,
            end: 24,
        }]);
        reader.handle_input(&key(KeyCode::Character('o')));
        let mut output = Vec::new();
        reader.draw(&mut output)?;
        assert!(String::from_utf8_lossy(&output).contains("Title continued"));
        reader.handle_input(&key(KeyCode::Enter));
        assert_eq!(reader.top, 2);
        Ok(())
    }

    #[test]
    fn refresh_keeps_the_same_offset_in_overlapping_runs() {
        let mut reader = Reader::new("xaaaaaaa", 4, 1);
        reader.handle_input(&key(KeyCode::Down));
        reader.refresh("xaaaaaaa", &[]);
        assert_eq!(reader.lines[reader.top], 4..8);
    }

    #[test]
    fn refresh_reanchors_a_selection_below_a_new_paragraph() {
        let mut reader = Reader::new("first\nneedle A\nneedle B\nlast", 30, 2);
        reader.find("needle");
        reader.handle_input(&key(KeyCode::Character('n')));
        reader.refresh("new\nneedle 0\nfirst\nneedle A\nneedle B\nlast", &[]);
        assert_eq!(&reader.text[reader.lines[reader.top].clone()], "needle B");
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Match 3/3")
        );
        reader.refresh("changed", &[]);
        assert_eq!(reader.top, 0);
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("No matches")
        );
    }

    #[test]
    fn jumping_to_an_article_keeps_the_whole_document_available() {
        let mut reader = Reader::new("Menu\nLinks\n제목\n\nHello\nMore", 40, 2);
        reader.jump_to_article("제목\n\nHello");
        assert_eq!(reader.top, 2);
        reader.handle_input(&key(KeyCode::Home));
        assert_eq!(reader.top, 0);
    }

    #[test]
    fn shrinking_a_window_keeps_a_visible_match_in_view() -> io::Result<()> {
        let mut reader = Reader::new("first\nsecond\nthird\n마지막", 60, 8);
        reader.find("마지막");
        reader.resize(12, 2);
        let mut output = Vec::new();
        reader.draw(&mut output)?;
        assert!(String::from_utf8_lossy(&output).contains("\x1b[7m마지막\x1b[0m"));
        Ok(())
    }

    #[test]
    fn prompt_consumes_shortcuts_and_cancel_preserves_the_view() {
        let mut reader = Reader::new("first\nsecond", 12, 1);
        reader.handle_input(&key(KeyCode::Down));
        reader.handle_input(&key(KeyCode::Character('/')));
        assert!(reader.handle_input(&key(KeyCode::Character('r'))));
        assert!(reader.handle_input(&key(KeyCode::Character('n'))));
        assert!(reader.status(crate::UiLanguage::En).starts_with("Find /rn"));
        assert!(reader.handle_input(&key(KeyCode::Escape)));
        assert_eq!(reader.top, 1);
        assert!(!reader.handle_input(&key(KeyCode::Escape)));
        reader.handle_input(&key(KeyCode::Character('/')));
        reader.handle_input(&key(KeyCode::Character('x')));
        reader.handle_input(&key(KeyCode::Enter));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("No matches")
        );
        assert_eq!(reader.top, 1);
    }

    #[test]
    fn prompt_limits_input_and_removes_terminal_and_bidi_controls() {
        let mut reader = Reader::new("safe", 12, 1);
        reader.handle_input(&key(KeyCode::Character('/')));
        reader.handle_input(&InputEvent::Paste("x".repeat(MAX_QUERY_BYTES + 1)));
        assert!(reader.status(crate::UiLanguage::En).starts_with("Find / "));
        reader.handle_input(&InputEvent::Paste("x".repeat(MAX_QUERY_BYTES)));
        reader.handle_input(&key(KeyCode::Character('!')));
        assert!(!reader.status(crate::UiLanguage::En).contains('!'));
        let mut clear = key(KeyCode::Character('u'));
        if let InputEvent::Key { modifiers, .. } = &mut clear {
            *modifiers = Modifiers::CONTROL;
        }
        reader.handle_input(&clear);
        reader.handle_input(&InputEvent::Paste("\x1b[2J".into()));
        reader.handle_input(&InputEvent::Paste("sa\u{202e}fe".into()));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Find /safe ")
        );
        reader.handle_input(&key(KeyCode::Enter));
        assert!(
            reader
                .status(crate::UiLanguage::En)
                .starts_with("Match 1/1")
        );
    }
}
