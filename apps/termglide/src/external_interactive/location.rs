//! The address field belongs to the terminal. Read a short list of previous
//! locations from this tab only on the first Up key, and drop it on dismissal.
use std::io;

use serde_json::{Value, json};
use tg_network::{CdpError, CdpTargetSession};
use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers};
use tg_url::MAX_ADDRESS_BYTES;
use url::Url;

use crate::address_bar::{AddressBar, Edit, directional_control};

#[derive(Default)]
pub(super) struct Location {
    field: AddressBar,
    recall: Option<Recall>,
}

struct Recall {
    // Newest first. Index zero in the UI is the user's original draft.
    addresses: Vec<String>,
    index: usize,
    draft: AddressBar,
}

fn web_address(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= MAX_ADDRESS_BYTES
}

fn addresses(history: &Value) -> Vec<String> {
    let Some(entries) = history["entries"].as_array() else {
        return Vec::new();
    };
    let Some(index) = history["currentIndex"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n < entries.len())
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut total = 0;
    for entry in entries[..index].iter().rev().take(64) {
        let Some(url) = entry["url"]
            .as_str()
            .filter(|raw| raw.len() <= MAX_ADDRESS_BYTES)
            .and_then(|raw| Url::parse(raw).ok())
            .filter(web_address)
        else {
            continue;
        };
        if found.iter().any(|value: &String| value == url.as_str()) {
            continue;
        }
        total += url.as_str().len();
        if total > 64 * 1024 {
            break;
        }
        found.push(url.to_string());
        if found.len() == 20 {
            break;
        }
    }
    found
}

fn selected(text: String) -> AddressBar {
    let mut field = AddressBar::default();
    field.edit(&InputEvent::Paste(text));
    field.select_all();
    field
}

impl Location {
    pub(super) fn current(url: &Url) -> Self {
        if !web_address(url) {
            return Self::default();
        }
        Self {
            field: selected(url.to_string()),
            recall: None,
        }
    }

    pub(super) fn text(&self) -> &str {
        self.field.text()
    }

    pub(super) fn draw(
        &self,
        out: &mut Vec<u8>,
        rows: u16,
        columns: u16,
        ui: crate::UiLanguage,
    ) -> io::Result<()> {
        match ui {
            crate::UiLanguage::Ko => self.field.draw_prompt(out, rows, columns, "주소 (Esc)> "),
            crate::UiLanguage::En => self.field.draw(out, rows, columns),
        }
    }

    pub(super) fn edit(&mut self, input: &InputEvent) -> Edit {
        if matches!(input, InputEvent::Key {
            code: KeyCode::Character('a' | 'A' | 'l' | 'L'),
            kind: KeyEventKind::Press,
            modifiers, ..
        } if *modifiers == Modifiers::CONTROL)
        {
            return self.field.select_all();
        }
        // A pasted URL must never silently change its destination.
        if matches!(input, InputEvent::Paste(text) if text.chars().any(directional_control)) {
            return Edit::None;
        }
        // Moving the cursor or collapsing a selection must not lose the draft.
        let original = self.recall.as_ref().map(|_| self.text().to_owned());
        let action = self.field.edit(input);
        if original.is_some_and(|text| text != self.text()) {
            self.recall = None;
        }
        action
    }

    pub(super) async fn recall(
        &mut self,
        page: &mut CdpTargetSession<'_>,
        older: bool,
    ) -> Result<(), CdpError> {
        if self.recall.is_none() && older {
            let history = match page.send("Page.getNavigationHistory", json!({})).await {
                Ok(reply) => reply.result,
                Err(CdpError::Protocol(_) | CdpError::Timeout) => return Ok(()),
                Err(error) => return Err(error),
            };
            self.recall = Some(Recall {
                addresses: addresses(&history),
                index: 0,
                draft: AddressBar::default(),
            });
        }
        self.step(older);
        Ok(())
    }

    fn step(&mut self, older: bool) {
        let Some(recall) = &mut self.recall else {
            return;
        };
        let next = if older {
            (recall.index + 1).min(recall.addresses.len())
        } else {
            recall.index.saturating_sub(1)
        };
        if next == recall.index {
            return;
        }
        if recall.index == 0 {
            recall.draft = std::mem::take(&mut self.field);
        }
        self.field = if next == 0 {
            std::mem::take(&mut recall.draft)
        } else {
            selected(recall.addresses[next - 1].clone())
        };
        recall.index = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_ignores_unrelated_private_and_duplicate_entries() {
        let history = json!({"currentIndex": 7, "entries": [
            {"url":"about:blank"}, {"url":"https://a.test"},
            {"url":"file:///private"}, {"url":"https://user:pass@a.test"},
            {"url":"https://a.test/"}, {"url":"data:text/html,sensitive"},
            {"url":"https://b.test/page"}, {"url":"https://current.test"},
            {"url":"https://forward.test"}
        ]});
        assert_eq!(
            addresses(&history),
            ["https://b.test/page", "https://a.test/"]
        );
        assert!(addresses(&json!({"entries": [], "currentIndex": 7})).is_empty());
    }

    #[test]
    fn browsing_history_restores_a_draft_and_edits_do_not_leak_across_entries() {
        let mut bar = Location::default();
        bar.edit(&InputEvent::Paste("내 주소".into()));
        bar.recall = Some(Recall {
            addresses: vec!["https://a.test/".into()],
            index: 0,
            draft: AddressBar::default(),
        });
        bar.step(true);
        bar.step(true);
        assert_eq!(bar.text(), "https://a.test/");
        bar.edit(&InputEvent::Key {
            code: KeyCode::Right,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
            shifted_key: None,
            base_layout_key: None,
            text: None,
        });
        bar.step(false);
        assert_eq!(bar.text(), "내 주소");
        bar.step(true);
        bar.edit(&InputEvent::Paste("elsewhere".into()));
        bar.step(false);
        assert_eq!(bar.text(), "elsewhere");
    }

    #[test]
    fn current_location_does_not_echo_non_web_documents_or_credentials()
    -> Result<(), url::ParseError> {
        for raw in [
            "file:///fixture",
            "data:text/plain,sensitive",
            "https://u:p@example.org",
        ] {
            assert_eq!(Location::current(&Url::parse(raw)?).text(), "");
        }
        let url = Url::parse("https://example.org/path?text=abc#anchor")?;
        let mut location = Location::current(&url);
        assert_eq!(
            location.edit(&InputEvent::Paste("abc\u{202e}xyz".into())),
            Edit::None
        );
        assert_eq!(location.text(), url.as_str());
        Ok(())
    }
}
