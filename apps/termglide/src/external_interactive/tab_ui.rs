//! The tab bar and command palette share terminal-width and title handling.

use std::io::{self, Write};

use tg_terminal::{InputEvent, KeyCode, KeyEventKind, MouseButton};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::address_bar::{AddressBar, Edit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Switch(usize),
    New,
    Close,
    Next,
    Previous,
    Recent,
    Duplicate,
    MoveLeft,
    MoveRight,
    Reopen,
    Unload,
    Address,
    Reader,
    Links,
    Hints,
    Find,
    Demo,
    Language,
    Back,
    Forward,
    Reload,
    ZoomIn,
    ZoomOut,
    Help,
    Quit,
}

pub(super) fn clean(text: &str) -> String {
    let text = &text[..text.floor_char_boundary(1024)];
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' |
                    '\u{2066}'..='\u{206f}' | '\u{feff}'
                )
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut left = width - 1;
    let mut end = 0;
    for g in text.graphemes(true) {
        if g.width() > left {
            break;
        }
        left -= g.width();
        end += g.len();
    }
    format!("{}…", &text[..end])
}

fn prompt(text: &str, width: usize, ui: crate::UiLanguage) -> String {
    let query = clean(text);
    if query.is_empty() {
        return fit(
            ui.pick("/ Search tabs & commands", "/ 탭과 명령 검색"),
            width,
        );
    }
    if width < 4 {
        return fit(&query, width);
    }
    if query.width() <= width - 2 {
        return format!("/ {query}");
    }
    let mut left = width - 3;
    let mut start = query.len();
    for (offset, cluster) in query.grapheme_indices(true).rev() {
        if cluster.width() > left {
            break;
        }
        left -= cluster.width();
        start = offset;
    }
    format!("/ …{}", &query[start..])
}

struct Segment {
    command: Command,
    text: String,
}

// The same allocation drives both drawing and mouse hit tests. Keep a window
// around the active tab, then distribute the spare cells among visible titles.
fn layout(titles: &[String], active: usize, cols: u16) -> Vec<Segment> {
    let width = usize::from(cols);
    if width == 0 || active >= titles.len() {
        return Vec::new();
    }
    let buttons = if width >= 14 {
        7
    } else if width >= 6 {
        3
    } else {
        0
    };
    let available = width - buttons;
    let count = (available / 12).max(1).min(titles.len());
    let start = active.saturating_sub(count / 2).min(titles.len() - count);
    let mut segments = Vec::with_capacity(count + 2);
    for (offset, title) in titles[start..start + count].iter().enumerate() {
        let index = start + offset;
        let room = (available / count + usize::from(offset < available % count)).min(28);
        let number = (index + 1).to_string();
        let prefix = if room > number.len() + 2 {
            format!(" {number} ")
        } else {
            fit(&number, room)
        };
        let label = fit(&clean(title), room - prefix.width());
        let padding = room - prefix.width() - label.width();
        segments.push(Segment {
            command: Command::Switch(index),
            text: format!("{prefix}{label}{}", " ".repeat(padding)),
        });
    }
    if buttons == 7 {
        segments.push(Segment {
            command: Command::Close,
            text: " [x]".into(),
        });
    }
    if buttons > 0 {
        segments.push(Segment {
            command: Command::New,
            text: "[+]".into(),
        });
    }
    segments
}

pub(super) fn strip(
    out: &mut Vec<u8>,
    titles: &[String],
    active: usize,
    cols: u16,
    row: u16,
) -> io::Result<()> {
    if row == 0 || cols == 0 {
        return Ok(());
    }
    write!(out, "\x1b[{row};1H\x1b[0m\x1b[2K")?;
    for segment in layout(titles, active, cols) {
        let style = if segment.command == Command::Switch(active) {
            "\x1b[1;7m"
        } else {
            "\x1b[0m"
        };
        write!(out, "{style}{}", segment.text)?;
    }
    out.write_all(b"\x1b[0m")
}

pub(super) fn hit(titles: &[String], active: usize, cols: u16, column: u16) -> Option<Command> {
    let mut position = usize::from(column);
    for segment in layout(titles, active, cols) {
        if position < segment.text.width() {
            return Some(segment.command);
        }
        position -= segment.text.width();
    }
    None
}

pub(super) enum PaletteAction {
    Ignore,
    Redraw,
    Cancel,
    Run(Command),
}

struct Item {
    command: Command,
    title: String,
    hint: String,
    search: String,
}

impl Item {
    fn new(command: Command, title: String, hint: String, keywords: &str) -> Self {
        let search = format!("{title} {hint} {keywords}").to_lowercase();
        Self {
            command,
            title,
            hint,
            search,
        }
    }
}

pub(super) struct Palette {
    language: crate::UiLanguage,
    items: Vec<Item>,
    visible: Vec<usize>,
    selected: usize,
    query: AddressBar,
    confirm_unload: bool,
}

const WARNING: &[&str] = &[
    "Unload inactive tabs?",
    "Unsaved work and page history will be lost.",
    "Only URLs remain until you select a tab.",
    "Y  Unload     Esc  Cancel",
];

pub(super) fn can_show_warning(cols: u16, rows: u16, ui: crate::UiLanguage) -> bool {
    usize::from(rows) >= WARNING.len()
        && WARNING
            .iter()
            .all(|line| ui.label(line).width() <= usize::from(cols))
}

impl Palette {
    pub(super) fn startup(language: crate::UiLanguage) -> Self {
        let mut palette = Self::new(&[], 0, false, language);
        palette.items.retain(|item| {
            matches!(
                item.command,
                Command::Address
                    | Command::Demo
                    | Command::Language
                    | Command::Help
                    | Command::Quit
            )
        });
        palette.filter();
        palette
    }

    pub(super) fn confirming(&self) -> bool {
        self.confirm_unload
    }

    pub(super) fn new(
        titles: &[String],
        active: usize,
        can_reopen: bool,
        language: crate::UiLanguage,
    ) -> Self {
        use Command::*;
        let mut items = Vec::new();
        for (index, title) in titles.iter().enumerate() {
            let marker = if index == active { " *" } else { "" };
            let hint = if index < 9 {
                format!("Alt+{}", index + 1)
            } else {
                String::new()
            };
            items.push(Item::new(
                Switch(index),
                format!(
                    "{} {}  {}{marker}",
                    language.pick("Tab", "탭"),
                    index + 1,
                    clean(title)
                ),
                hint,
                "tab 탭 전환",
            ));
        }
        for (command, title, hint, keywords) in [
            (New, "New tab", "Ctrl+T", "새 탭 열기"),
            (Close, "Close tab", "Ctrl+W", "탭 닫기"),
            (Next, "Next tab", "Ctrl+N", "다음 탭"),
            (Previous, "Previous tab", "Ctrl+P", "이전 탭"),
            (Recent, "Last viewed tab", "Alt+0", "recent 최근 탭 전환"),
            (Duplicate, "Duplicate tab", "", "copy duplicate 탭 복제"),
            (MoveLeft, "Move tab left", "Ctrl+Shift+PgUp", "왼쪽 탭 이동"),
            (
                MoveRight,
                "Move tab right",
                "Ctrl+Shift+PgDn",
                "오른쪽 탭 이동",
            ),
            (Reopen, "Reopen closed tab", "Alt+U", "닫은 탭 복원"),
            (
                Unload,
                "Unload inactive tabs",
                "",
                "memory free 메모리 비활성 탭 해제",
            ),
            (Address, "Open address", "Ctrl+L", "주소 검색"),
            (Reader, "Read page", "F2", "읽기 본문"),
            (Find, "Find on page", "Ctrl+F", "페이지 찾기 검색"),
            (Links, "Browse links", "F3", "링크"),
            (
                Hints,
                "Show click hints",
                "F6",
                "keyboard hints 버튼 클릭 힌트",
            ),
            (Back, "Go back", "[", "뒤로"),
            (Forward, "Go forward", "]", "앞으로"),
            (Reload, "Reload", "Ctrl+R", "새로고침"),
            (ZoomIn, "Zoom in", "+", "확대"),
            (ZoomOut, "Zoom out", "-", "축소"),
            (Demo, "Try the offline demo", "F7", "example 데모 예제"),
            (
                Language,
                language.pick("한국어로 전환", "Use English"),
                "",
                "English Korean language 한국어 영어 언어",
            ),
            (Help, "Show shortcuts", "F1", "도움말 단축키"),
            (Quit, "Quit TermGlide", "Ctrl+C", "종료"),
        ] {
            if (command != Reopen || can_reopen)
                && (!matches!(command, Unload | Recent) || titles.len() > 1)
                && (command != MoveLeft || active > 0)
                && (command != MoveRight || active + 1 < titles.len())
            {
                let mut item = Item::new(command, title.into(), hint.into(), keywords);
                item.title = language.label(title).to_owned();
                if item.title != title {
                    item.search.push(' ');
                    item.search.push_str(&item.title.to_lowercase());
                }
                items.push(item);
            }
        }
        Self {
            language,
            visible: (0..items.len()).collect(),
            selected: active.min(titles.len().saturating_sub(1)),
            items,
            query: AddressBar::default(),
            confirm_unload: false,
        }
    }

    pub(super) fn with_hosts<'a>(mut self, hosts: impl Iterator<Item = Option<&'a str>>) -> Self {
        for (item, host) in self.items.iter_mut().zip(hosts) {
            if let Some(host) = host
                && matches!(item.command, Command::Switch(_))
            {
                item.search.push(' ');
                item.search.push_str(&host.to_ascii_lowercase());
            }
        }
        self
    }

    fn filter(&mut self) {
        let query = clean(self.query.text()).to_lowercase();
        self.visible.clear();
        for (index, item) in self.items.iter().enumerate() {
            if query
                .split_whitespace()
                .all(|word| item.search.contains(word))
            {
                self.visible.push(index);
            }
        }
        // Keep the default order for equal scores. "Chapter B" must prefer
        // that phrase over the B in "Tab 1" and a separate "Chapter A".
        if !query.is_empty() {
            self.visible.sort_by_key(|&index| {
                let search = &self.items[index].search;
                if search.starts_with(&query) {
                    0
                } else if search.contains(&query) {
                    1
                } else {
                    2
                }
            });
        }
        self.selected = 0;
    }

    fn first(&self, rows: u16) -> usize {
        let page = usize::from(rows.saturating_sub(1)).max(1);
        self.selected
            .saturating_sub(page / 2)
            .min(self.visible.len().saturating_sub(page))
    }

    pub(super) fn input(&mut self, input: &InputEvent, rows: u16) -> PaletteAction {
        if self.confirm_unload {
            return match input {
                InputEvent::Key {
                    code: KeyCode::Escape,
                    kind: KeyEventKind::Press,
                    ..
                } => PaletteAction::Cancel,
                InputEvent::Key {
                    code: KeyCode::Character('Y' | 'y'),
                    modifiers,
                    kind: KeyEventKind::Press,
                    ..
                } if (*modifiers - tg_terminal::Modifiers::SHIFT).is_empty() => {
                    PaletteAction::Run(Command::Unload)
                }
                _ => PaletteAction::Ignore,
            };
        }
        match self.choose(input, rows) {
            PaletteAction::Run(Command::Unload) => {
                self.confirm_unload = true;
                PaletteAction::Redraw
            }
            other => other,
        }
    }

    fn choose(&mut self, input: &InputEvent, rows: u16) -> PaletteAction {
        let extra = match input {
            InputEvent::Paste(text) => text.len(),
            InputEvent::Key {
                code: KeyCode::Character(ch),
                modifiers,
                ..
            } if !modifiers.contains(tg_terminal::Modifiers::CONTROL) => ch.len_utf8(),
            _ => 0,
        };
        if extra > 256usize.saturating_sub(self.query.text().len()) {
            return PaletteAction::Ignore;
        }
        let page = usize::from(rows.saturating_sub(1)).max(1);
        let last = self.visible.len().saturating_sub(1);
        let next = match input {
            InputEvent::Key {
                kind: KeyEventKind::Release,
                ..
            } => return PaletteAction::Ignore,
            InputEvent::Key {
                code: KeyCode::Down,
                ..
            }
            | InputEvent::Mouse {
                button: MouseButton::WheelDown,
                ..
            } => self.selected + 1,
            InputEvent::Key {
                code: KeyCode::Up, ..
            }
            | InputEvent::Mouse {
                button: MouseButton::WheelUp,
                ..
            } => self.selected.saturating_sub(1),
            InputEvent::Key {
                code: KeyCode::PageDown,
                ..
            } => self.selected + page,
            InputEvent::Key {
                code: KeyCode::PageUp,
                ..
            } => self.selected.saturating_sub(page),
            InputEvent::Mouse {
                button: MouseButton::Left,
                pressed: true,
                row,
                ..
            } if *row > 0 && *row < rows => {
                let position = self.first(rows) + usize::from(*row) - 1;
                return self
                    .visible
                    .get(position)
                    .map_or(PaletteAction::Ignore, |&index| {
                        PaletteAction::Run(self.items[index].command)
                    });
            }
            _ => {
                return match self.query.edit(input) {
                    Edit::Cancel => PaletteAction::Cancel,
                    Edit::Submit => self
                        .visible
                        .get(self.selected)
                        .map_or(PaletteAction::Ignore, |&index| {
                            PaletteAction::Run(self.items[index].command)
                        }),
                    Edit::Redraw => {
                        self.filter();
                        PaletteAction::Redraw
                    }
                    Edit::None => PaletteAction::Ignore,
                };
            }
        };
        self.selected = next.min(last);
        PaletteAction::Redraw
    }

    pub(super) fn draw(&self, out: &mut Vec<u8>, cols: u16, rows: u16) -> io::Result<()> {
        let width = usize::from(cols);
        let first = self.first(rows);
        for row in 0..rows {
            write!(out, "\x1b[{};1H\x1b[0m\x1b[2K", row + 1)?;
            if self.confirm_unload {
                let lines = if can_show_warning(cols, rows, self.language) {
                    WARNING
                } else {
                    &["Resize to show warning", "Esc  Cancel"]
                };
                if let Some(line) = lines.get(usize::from(row)) {
                    write!(out, "{}", fit(self.language.label(line), width))?;
                }
                continue;
            }
            if row == 0 {
                write!(
                    out,
                    "\x1b[1m{}\x1b[0m",
                    prompt(self.query.text(), width, self.language)
                )?;
                continue;
            }
            let position = first + usize::from(row) - 1;
            let Some(&index) = self.visible.get(position) else {
                if position == 0 {
                    write!(
                        out,
                        "{}",
                        fit(self.language.pick("No matches", "검색 결과 없음"), width)
                    )?;
                }
                continue;
            };
            let item = &self.items[index];
            let hint = if width >= 30 && !item.hint.is_empty() {
                &item.hint
            } else {
                ""
            };
            let title = fit(
                &format!("  {}", item.title),
                width - hint.len() - usize::from(!hint.is_empty()) * 2,
            );
            let padding = width - title.width() - hint.len();
            let style = if position == self.selected {
                "\x1b[7m"
            } else {
                ""
            };
            write!(out, "{style}{title}{}{hint}\x1b[0m", " ".repeat(padding))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tg_terminal::Modifiers;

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
    fn language_switch_does_not_localize_web_content_or_hide_the_warning() -> io::Result<()> {
        let mut menu = Palette::new(
            &["New tab".into(), "Docs".into()],
            0,
            false,
            crate::UiLanguage::Ko,
        );
        let mut out = Vec::new();
        menu.draw(&mut out, 80, 34)?;
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("탭 1  New tab"));
        assert!(text.contains("새 탭"));
        assert!(text.contains("Use English"));
        menu.input(&InputEvent::Paste("unload".into()), 16);
        menu.input(&key(KeyCode::Enter), 16);
        assert!(menu.confirming());
        out.clear();
        menu.draw(&mut out, 80, 16)?;
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("방문 기록이 사라집니다"));
        assert!(!can_show_warning(10, 16, crate::UiLanguage::Ko));
        Ok(())
    }

    #[test]
    fn strip_and_mouse_agree_on_every_column() -> io::Result<()> {
        let titles = vec!["한글 🚲".to_owned(); 16];
        for cols in 1..=120 {
            let segments = layout(&titles, 14, cols);
            let mut x = 0;
            for segment in segments {
                for _ in 0..segment.text.width() {
                    assert_eq!(hit(&titles, 14, cols, x), Some(segment.command));
                    x += 1;
                }
            }
            assert!(x <= cols);
            assert!(hit(&titles, 14, cols, x).is_none());
            assert!((0..cols).any(|x| hit(&titles, 14, cols, x) == Some(Command::Switch(14))));
        }
        let mut out = Vec::new();
        strip(&mut out, &titles, 14, 80, 24)?;
        assert!(out.starts_with(b"\x1b[24;1H"));
        assert!(out.ends_with(b"[+]\x1b[0m"));
        Ok(())
    }

    #[test]
    fn search_can_use_a_host_absent_from_the_tab_title() {
        let mut palette = Palette::new(
            &["Inbox".into(), "Docs".into()],
            0,
            false,
            crate::UiLanguage::En,
        )
        .with_hosts([Some("example.org"), Some("guides.test")].into_iter());
        palette.input(&InputEvent::Paste("guides.test".to_owned()), 8);
        assert!(matches!(
            palette.input(&key(KeyCode::Enter), 8),
            PaletteAction::Run(Command::Switch(1))
        ));
    }

    #[test]
    fn a_contiguous_title_beats_independent_tab_and_title_matches() {
        let mut palette = Palette::new(
            &["Chapter A".into(), "Chapter B".into()],
            0,
            false,
            crate::UiLanguage::En,
        );
        palette.input(&InputEvent::Paste("chapter b".into()), 8);
        assert!(matches!(
            palette.input(&key(KeyCode::Enter), 8),
            PaletteAction::Run(Command::Switch(1))
        ));
        let mut palette = Palette::new(&["Close document".into()], 0, false, crate::UiLanguage::En);
        palette.input(&InputEvent::Paste("close".into()), 8);
        assert!(matches!(
            palette.input(&key(KeyCode::Enter), 8),
            PaletteAction::Run(Command::Close)
        ));
    }

    #[test]
    fn untrusted_titles_cannot_control_the_terminal() -> io::Result<()> {
        let titles = vec!["\x1b]0;title\x07\u{202e}\u{2067}한글".to_owned()];
        let mut out = Vec::new();
        strip(&mut out, &titles, 0, 40, 15)?;
        Palette::new(&titles, 0, false, crate::UiLanguage::En).draw(&mut out, 40, 8)?;
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains("\x1b]"));
        assert!(!text.contains(['\x07', '\u{202e}', '\u{2067}']));
        assert!(text.contains("한글"));
        Ok(())
    }

    #[test]
    fn narrow_prompt_keeps_complete_graphemes_and_newest_text() {
        assert_eq!(prompt("한글 검색", 7, crate::UiLanguage::En), "/ …검색");
        assert_eq!(prompt("AB", 4, crate::UiLanguage::En), "/ AB");
    }

    #[test]
    fn clicking_a_scrolled_result_runs_the_displayed_command() -> io::Result<()> {
        let mut palette = Palette::new(&[], 0, false, crate::UiLanguage::En);
        palette.input(&key(KeyCode::PageDown), 4);
        let mut out = Vec::new();
        palette.draw(&mut out, 50, 4)?;
        assert!(String::from_utf8_lossy(&out).contains("Next tab"));
        let click = InputEvent::Mouse {
            button: MouseButton::Left,
            pressed: true,
            column: 4,
            row: 1,
            modifiers: Modifiers::empty(),
        };
        assert!(matches!(
            palette.input(&click, 4),
            PaletteAction::Run(Command::Next)
        ));
        Ok(())
    }

    #[test]
    fn unloading_requires_a_separate_explicit_keypress() -> io::Result<()> {
        let mut menu = Palette::new(
            &["one".into(), "two".into()],
            0,
            false,
            crate::UiLanguage::En,
        );
        menu.input(&InputEvent::Paste("메모리".into()), 6);
        assert!(matches!(
            menu.input(&key(KeyCode::Enter), 6),
            PaletteAction::Redraw
        ));
        let mut output = Vec::new();
        menu.draw(&mut output, 64, 6)?;
        assert!(String::from_utf8_lossy(&output).contains("Unsaved work"));
        assert!(matches!(
            menu.input(&key(KeyCode::Enter), 6),
            PaletteAction::Ignore
        ));
        assert!(matches!(
            menu.input(&InputEvent::Paste("y".into()), 6),
            PaletteAction::Ignore
        ));
        assert!(matches!(
            menu.input(&key(KeyCode::Character('y')), 6),
            PaletteAction::Run(Command::Unload)
        ));
        assert!(!can_show_warning(30, 3, crate::UiLanguage::En));
        Ok(())
    }

    #[test]
    fn filter_and_run_tabs_or_commands() {
        let titles = vec!["Home".to_owned(), "한글 문서".to_owned()];
        for (query, command) in [
            ("한글", Command::Switch(1)),
            ("HOME", Command::Switch(0)),
            ("새 탭", Command::New),
            ("ctrl+w", Command::Close),
            ("복원", Command::Reopen),
        ] {
            let mut palette = Palette::new(&titles, 0, true, crate::UiLanguage::En);
            palette.input(&InputEvent::Paste(query.to_owned()), 6);
            assert!(
                matches!(palette.input(&key(KeyCode::Enter),6), PaletteAction::Run(result) if result == command)
            );
        }
        let mut palette = Palette::new(&titles, 0, false, crate::UiLanguage::En);
        palette.input(&InputEvent::Paste("복원".to_owned()), 6);
        assert!(matches!(
            palette.input(&key(KeyCode::Enter), 6),
            PaletteAction::Ignore
        ));
        assert!(matches!(
            palette.input(&key(KeyCode::Escape), 6),
            PaletteAction::Cancel
        ));
    }
}
