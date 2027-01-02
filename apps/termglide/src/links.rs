//! Keyboard navigation for links in the main document.

use std::io::{self, Write};

use tg_network::{CdpError, CdpTargetSession};
use tg_terminal::{InputEvent, KeyCode, KeyEventKind, MouseButton};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use url::Url;

use crate::address_bar::{AddressBar, Edit};

const MAX_LINKS: usize = 200;
const MAX_URL_BYTES: usize = 8192;
const MAX_LABEL_BYTES: usize = 1024;

// Bound both the number of layout checks and the size of the CDP reply.
const ANCHORS: &str = r#"function (scope) {
    const links = scope === document ? document.links :
        scope.matches('a[href]') ? [scope] : scope.querySelectorAll('a[href]');
    const result = [];
    for (let i = 0; i < links.length && i < 2000 && result.length < 200; i++) {
        const a = links[i];
        if (a.localName !== 'a' || !['http:', 'https:'].includes(a.protocol) ||
            a.username || a.password || a.href.length > 8192) continue;
        if (!a.checkVisibility({checkOpacity: true, checkVisibilityCSS: true})) continue;
        const rect = a.getBoundingClientRect();
        if (!rect.width || !rect.height) continue;
        const label = a.innerText || a.getAttribute('aria-label') || a.title ||
            a.querySelector('img[alt]')?.alt || '';
        result.push([a.href, label.slice(0, 256).toWellFormed()]);
    }
    return result;
}"#;

pub(crate) enum LinkAction {
    Open(Url),
    Close,
    Redraw,
    Ignore,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Link {
    pub url: Url,
    pub origin: String,
    pub label: String,
}

impl Link {
    fn parse(href: &str, label: &str) -> Option<Self> {
        if href.len() > MAX_URL_BYTES || href.chars().any(char::is_control) {
            return None;
        }
        let url = Url::parse(href).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let origin = url.origin().ascii_serialization();
        let label = clean(&label[..label.floor_char_boundary(MAX_LABEL_BYTES)]);
        let label = if label.is_empty() {
            url.path().to_owned()
        } else {
            label
        };
        Some(Self { url, origin, label })
    }
}

pub(crate) struct Links {
    all: Vec<Link>,
    visible: Vec<usize>,
    selected: usize,
    filter: AddressBar,
    pressed: Option<usize>,
}

impl Links {
    pub(crate) async fn load(target: &mut CdpTargetSession<'_>) -> Result<Option<Self>, CdpError> {
        let all = Self::extract(target, None).await?;
        Ok((!all.is_empty()).then(|| Self::new(all)))
    }

    pub(crate) async fn extract(
        target: &mut CdpTargetSession<'_>,
        scope: Option<&str>,
    ) -> Result<Vec<Link>, CdpError> {
        let evaluation =
            crate::isolated::scoped(target, scope, ANCHORS, serde_json::Value::Null).await?;
        let entries = evaluation
            .as_array()
            .ok_or(CdpError::InvalidResponse("visible links"))?;
        let all = entries
            .iter()
            .take(MAX_LINKS)
            .filter_map(|entry| Link::parse(entry[0].as_str()?, entry[1].as_str()?))
            .collect::<Vec<_>>();
        Ok(all)
    }

    fn new(all: Vec<Link>) -> Self {
        Self {
            visible: (0..all.len()).collect(),
            all,
            selected: 0,
            filter: AddressBar::default(),
            pressed: None,
        }
    }

    pub(crate) fn reset_pointer(&mut self) {
        self.pressed = None;
    }

    fn first(&self, rows: u16) -> usize {
        let page = usize::from(rows.saturating_sub(1)).max(1);
        self.selected / page * page
    }

    pub(crate) fn status(&self, language: crate::UiLanguage) -> String {
        let position = if self.visible.is_empty() {
            0
        } else {
            self.selected + 1
        };
        if language == crate::UiLanguage::Ko {
            return format!(
                "링크 {position}/{}  Esc 뒤로  Enter 열기  입력으로 검색  ↑↓ 이동  Ctrl-C 종료",
                self.visible.len()
            );
        }
        format!(
            "Links {position}/{}  Esc Back  Ctrl-C Quit  Enter Open  Type to filter  Up/Down  PgUp/PgDn",
            self.visible.len()
        )
    }

    pub(crate) fn handle_input(&mut self, input: &InputEvent, rows: u16) -> LinkAction {
        let page = usize::from(rows.saturating_sub(1)).max(1);
        let pressed = self.pressed.take();
        if let InputEvent::Mouse {
            button,
            row,
            pressed: down,
            ..
        } = input
        {
            let header = u16::from(rows > 1);
            let last = self.visible.len().saturating_sub(1);
            match button {
                MouseButton::WheelUp => self.selected = self.selected.saturating_sub(3),
                MouseButton::WheelDown => self.selected = (self.selected + 3).min(last),
                MouseButton::Left if *row >= header && *row < rows => {
                    let position = self.first(rows) + usize::from(*row - header);
                    let Some(&index) = self.visible.get(position) else {
                        return LinkAction::Ignore;
                    };
                    if *down {
                        self.selected = position;
                        self.pressed = Some(index);
                    } else if pressed == Some(index) {
                        return LinkAction::Open(self.all[index].url.clone());
                    } else {
                        return LinkAction::Ignore;
                    }
                }
                _ => return LinkAction::Ignore,
            }
            return LinkAction::Redraw;
        }
        if let InputEvent::Key { code, kind, .. } = input
            && *kind != KeyEventKind::Release
        {
            let next = match code {
                KeyCode::Up => self.selected.saturating_sub(1),
                KeyCode::Down => self.selected + 1,
                KeyCode::PageUp => self.selected.saturating_sub(page),
                KeyCode::PageDown => self.selected + page,
                KeyCode::Home => 0,
                KeyCode::End => self.visible.len().saturating_sub(1),
                _ => return self.edit_filter(input),
            };
            self.selected = next.min(self.visible.len().saturating_sub(1));
            return LinkAction::Redraw;
        }
        self.edit_filter(input)
    }

    fn edit_filter(&mut self, input: &InputEvent) -> LinkAction {
        match self.filter.edit_limited(input, 256) {
            Edit::Submit => self
                .visible
                .get(self.selected)
                .map_or(LinkAction::Ignore, |&index| {
                    LinkAction::Open(self.all[index].url.clone())
                }),
            Edit::Cancel => LinkAction::Close,
            Edit::None => LinkAction::Ignore,
            Edit::Redraw => {
                let query = clean(self.filter.text()).to_lowercase();
                self.visible.clear();
                for (index, link) in self.all.iter().enumerate() {
                    let label = link.label.to_lowercase();
                    let path = link.url.path().to_ascii_lowercase();
                    if query.split_whitespace().all(|word| {
                        link.origin.contains(word) || label.contains(word) || path.contains(word)
                    }) {
                        self.visible.push(index);
                    }
                }
                self.selected = 0;
                LinkAction::Redraw
            }
        }
    }

    pub(crate) fn draw(
        &self,
        out: &mut Vec<u8>,
        columns: u16,
        rows: u16,
        language: crate::UiLanguage,
    ) -> io::Result<()> {
        let width = usize::from(columns);
        let header = usize::from(rows > 1);
        let first = self.first(rows);
        for row in 0..usize::from(rows) {
            if row < header {
                self.filter
                    .draw_prompt(out, 1, columns, language.pick("Filter> ", "필터> "))?;
                continue;
            }
            write!(out, "\x1b[{};1H\x1b[0m\x1b[2K", row + 1)?;
            let position = first + row - header;
            let Some(&index) = self.visible.get(position) else {
                if position == 0 {
                    write!(
                        out,
                        "{}",
                        fit(
                            language.pick("No matching links", "일치하는 링크 없음"),
                            width
                        )
                    )?;
                }
                continue;
            };
            let link = &self.all[index];
            // Keep the destination ahead of the untrusted label, even on narrow screens.
            let line = format!("{}  {}", link.origin, link.label);
            let line = fit(&line, width);
            if position == self.selected {
                write!(out, "\x1b[7m{line}\x1b[0m")?;
            } else {
                write!(out, "{line}")?;
            }
        }
        Ok(())
    }
}

fn clean(text: &str) -> String {
    let mut safe = String::new();
    for ch in text.chars() {
        match ch {
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}' => {}
            ch if ch.is_whitespace() => {
                if !safe.is_empty() && !safe.ends_with(' ') {
                    safe.push(' ');
                }
            }
            ch if !ch.is_control() => safe.push(ch),
            _ => {}
        }
    }
    safe.truncate(safe.trim_end().len());
    safe
}

fn fit(text: &str, columns: usize) -> String {
    if text.width() <= columns {
        return text.to_owned();
    }
    if columns == 0 {
        return String::new();
    }
    let mut remaining = columns - 1;
    let mut line = String::new();
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if width > remaining {
            break;
        }
        line.push_str(grapheme);
        remaining -= width;
    }
    line.push('…');
    line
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
    fn only_http_destinations_without_credentials_or_controls_are_openable() {
        for href in [
            "javascript:alert(1)",
            "file:///tmp/page",
            "data:text/html,hello",
            "https://user@example.com/",
            "https://user:pass@example.com/",
            "https://example.com/\n",
            "https://example.com/\u{9b}",
        ] {
            assert!(Link::parse(href, "label").is_none());
        }
    }

    #[test]
    fn draw_shows_actual_origin_without_query_fragment_or_terminal_controls() -> io::Result<()> {
        let link = Link::parse(
            "https://example.org:8443/page?hidden=1#secret",
            "가\x1b[2J\u{9b}\u{202e}나\n끝",
        )
        .ok_or_else(|| io::Error::other("missing link"))?;
        let links = Links::new(vec![link]);
        let mut out = Vec::new();
        links.draw(&mut out, 100, 2, crate::UiLanguage::En)?;
        let line = String::from_utf8_lossy(&out);
        assert!(line.contains("https://example.org:8443  가[2J나 끝"));
        assert!(!line.contains("hidden") && !line.contains("secret"));
        assert!(
            !line.contains("\x1b[2J") && !line.contains('\u{202e}') && !line.contains('\u{9b}')
        );
        assert!(links.status(crate::UiLanguage::En).contains("Ctrl-C Quit"));
        Ok(())
    }

    #[test]
    fn filter_and_keyboard_selection_keep_the_full_url() {
        let mut links = Links::new(
            [
                ("https://other.test/", "Intro"),
                ("https://docs.test/first", "가이드"),
                ("https://docs.test/second?x=1#section", "Guide"),
            ]
            .into_iter()
            .filter_map(|(href, label)| Link::parse(href, label))
            .collect(),
        );
        links.handle_input(&InputEvent::Paste("DOCS".into()), 2);
        assert_eq!(links.visible.len(), 2);
        links.handle_input(&key(KeyCode::PageDown), 2);
        assert!(matches!(links.handle_input(&key(KeyCode::Enter), 2),
            LinkAction::Open(url) if url.as_str() == "https://docs.test/second?x=1#section"));
        links.handle_input(&key(KeyCode::Character('x')), 2);
        assert!(matches!(
            links.handle_input(&key(KeyCode::Enter), 2),
            LinkAction::Ignore
        ));
        assert!(matches!(
            links.handle_input(&key(KeyCode::Escape), 2),
            LinkAction::Close
        ));
    }

    #[test]
    fn mouse_actions_use_the_visible_page_and_cancel_on_drag_or_resize() {
        let mut links = Links::new(
            (0..12)
                .filter_map(|id| {
                    Link::parse(
                        &format!("https://docs.test/guide/{id}?token=private"),
                        "설치 안내",
                    )
                })
                .collect(),
        );
        let mouse = |button, row, pressed| InputEvent::Mouse {
            button,
            row,
            column: 5,
            pressed,
            modifiers: tg_terminal::Modifiers::empty(),
        };
        let click = |row, pressed| mouse(MouseButton::Left, row, pressed);
        links.handle_input(&InputEvent::Paste("설치 guide".into()), 4);
        assert_eq!(links.visible.len(), 12);
        links.handle_input(&mouse(MouseButton::WheelDown, 2, true), 4);
        assert_eq!(links.selected, 3);
        assert!(matches!(
            links.handle_input(&click(2, true), 4),
            LinkAction::Redraw
        ));
        assert!(matches!(
            links.handle_input(&click(1, false), 4),
            LinkAction::Ignore
        ));
        links.handle_input(&click(2, true), 4);
        links.reset_pointer();
        assert!(matches!(
            links.handle_input(&click(2, false), 4),
            LinkAction::Ignore
        ));
        links.handle_input(&click(2, true), 4);
        assert!(
            matches!(links.handle_input(&click(2,false),4),LinkAction::Open(url) if url.path()=="/guide/4")
        );
        links.handle_input(&InputEvent::Paste(" private".into()), 4);
        assert!(links.visible.is_empty());
    }

    #[test]
    fn narrow_terminals_never_split_graphemes_or_hide_the_selection() -> io::Result<()> {
        let links = Links::new(
            Link::parse("https://example.org", "한글")
                .into_iter()
                .collect(),
        );
        for columns in 0..4 {
            for rows in 0..3 {
                let mut out = Vec::new();
                links.draw(&mut out, columns, rows, crate::UiLanguage::En)?;
                if rows > 0 && columns > 0 {
                    assert!(String::from_utf8_lossy(&out).contains("\x1b[7m"));
                }
            }
        }
        assert_eq!(fit("한글", 3), "한…");
        assert_eq!(fit("한글", 1), "…");
        Ok(())
    }
}
