//! Local startup and help rendering. The bottom row always belongs to the
//! address field or status bar. Short terminals get the essential shortcuts.
use std::io::{self, Write};

use tg_terminal::ColorLevel;

type Shortcut = (&'static str, &'static str);

const BROWSE: &[Shortcut] = &[
    ("g", "New URL or search"),
    ("Ctrl-L", "Edit current URL"),
    ("h / F6", "Click by label"),
    ("f / F3", "Find links"),
    ("[  ]", "Back / forward"),
    ("+  -", "Zoom in / out"),
    ("l / Ctrl-R", "Reload page"),
];
const TABS: &[Shortcut] = &[
    ("Ctrl-K", "Tabs and commands"),
    ("Ctrl-T", "New tab"),
    ("Ctrl-W", "Close tab"),
    ("Ctrl-N / P", "Next / previous"),
    ("Alt-1..9", "Go to a tab"),
    ("Alt-0", "Last viewed tab"),
    ("Alt-Enter", "Open in new tab"),
    ("Alt-U", "Reopen last URL"),
];
const READ: &[Shortcut] = &[
    ("r / F2", "Read page text"),
    ("/  n  N", "Find and cycle hits"),
    ("o", "Section outline"),
    ("Tab", "Next heading"),
    ("j  k", "Scroll down / up"),
    ("Ctrl-R", "Refresh text"),
];
const GENERAL: &[Shortcut] = &[
    ("Ctrl-F", "Find on page"),
    ("Tab", "Focus next control"),
    ("Enter", "Activate control"),
    ("? / F1", "Show shortcuts"),
    ("Esc", "Close panel"),
    ("Ctrl-C", "Quit"),
];
const COMPACT: &[Shortcut] = &[
    ("F7", "Try demo"),
    ("g", "URL or search"),
    ("h", "Click labels"),
    ("r", "Read text"),
    ("f", "Links"),
    ("^K", "Commands"),
    ("^T", "New tab"),
    ("^W", "Close tab"),
    ("^L", "Edit address"),
    ("[ ]", "History"),
    ("+ -", "Zoom"),
    ("Tab", "Focus"),
    ("Esc", "Back"),
    ("^C", "Quit"),
];

struct Guide<'a> {
    out: &'a mut Vec<u8>,
    language: crate::UiLanguage,
    outer: usize,
    height: usize,
    width: usize,
    start: usize,
    top: usize,
    badge: &'static str,
    accent: &'static str,
}

impl Guide<'_> {
    fn text(&mut self, x: usize, y: usize, style: &str, text: &'static str) -> io::Result<()> {
        let row = self.top + y;
        let col = self.start + x;
        if row >= self.height || x >= self.width {
            return Ok(());
        }
        let room = self.outer.saturating_sub(col).min(self.width - x);
        if room > 0 {
            write!(
                self.out,
                "\x1b[{};{}H{style}{}\x1b[0m",
                row + 1,
                col + 1,
                super::tab_ui::fit(self.language.label(text), room)
            )?;
        }
        Ok(())
    }

    fn section(
        &mut self,
        x: usize,
        y: usize,
        title: &'static str,
        entries: &[Shortcut],
    ) -> io::Result<()> {
        self.text(x, y, self.accent, title)?;
        for (i, (key, description)) in entries.iter().enumerate() {
            self.text(x, y + i + 1, "\x1b[1m", key)?;
            self.text(x + 13, y + i + 1, "", description)?;
        }
        Ok(())
    }
}

pub(super) fn draw(
    out: &mut Vec<u8>,
    columns: u16,
    rows: u16,
    color: ColorLevel,
    startup: bool,
    language: crate::UiLanguage,
) -> io::Result<()> {
    let outer = usize::from(columns);
    let height = usize::from(rows.saturating_sub(1));
    out.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");
    if outer == 0 || height == 0 {
        return Ok(());
    }
    let wide = outer >= 72 && height >= 20;
    let width = if wide {
        outer.saturating_sub(4).clamp(70, 90)
    } else {
        outer.min(46)
    };
    let used = if wide {
        20
    } else {
        (COMPACT.len() + 3).min(height)
    };
    let (badge, accent) = match color {
        ColorLevel::TrueColor => (
            "\x1b[1;38;2;10;39;39;48;2;130;229;197m",
            "\x1b[1;38;2;49;165;147m",
        ),
        ColorLevel::Ansi256 => ("\x1b[1;38;5;16;48;5;115m", "\x1b[1;38;5;36m"),
        ColorLevel::Ansi16 => ("\x1b[1;30;46m", "\x1b[1;36m"),
        ColorLevel::Monochrome => ("\x1b[1;7m", "\x1b[1;4m"),
    };
    let mut ui = Guide {
        out,
        language,
        outer,
        height,
        width,
        start: (outer - width) / 2,
        top: (height - used) / 2,
        badge,
        accent,
    };
    ui.text(0, 0, ui.badge, " TermGlide ")?;
    if width >= 26 {
        ui.text(13, 0, "", concat!("v", env!("CARGO_PKG_VERSION")))?;
    }
    if wide {
        let mid = width - 32;
        ui.text(mid, 0, "\x1b[1m", "F7   Try the offline demo")?;
        let caption = if startup {
            "Type an address or search below. Press Enter to go."
        } else {
            "Press Esc to return to the page."
        };
        ui.text(0, 2, "", caption)?;
        ui.section(0, 4, "BROWSE", BROWSE)?;
        ui.section(mid, 4, "TABS", TABS)?;
        ui.section(0, 13, "READER", READ)?;
        ui.section(mid, 13, "CONTROLS", GENERAL)?;
    } else {
        let start = if height >= 9 { 2 } else { 1 };
        let label = if width >= 21 { 7 } else { 4 };
        let reserve_quit = height >= 3 && height < COMPACT.len() + start;
        let room = height.saturating_sub(start + usize::from(reserve_quit));
        for (i, (key, description)) in COMPACT.iter().take(room).enumerate() {
            ui.text(0, i + start, ui.accent, key)?;
            ui.text(label, i + start, "", description)?;
        }
        if reserve_quit {
            ui.text(0, height - 1, "\x1b[1m", "^C  Quit")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn korean_shortcuts_fit_through_both_layout_breakpoints() -> io::Result<()> {
        for width in 1..=96 {
            for height in [1, 2, 6, 12, 20, 21, 25] {
                let mut out = Vec::new();
                draw(
                    &mut out,
                    width,
                    height,
                    ColorLevel::TrueColor,
                    true,
                    crate::UiLanguage::Ko,
                )?;
                let text = std::str::from_utf8(&out).map_err(io::Error::other)?;
                assert!(!text.contains(&format!("\x1b[{height};1H")));
                if width >= 72 && height >= 21 {
                    assert!(text.contains("오프라인 데모 열기"));
                    assert!(text.contains("목차"));
                }
                if width >= 12 && height == 6 {
                    assert!(text.contains("^C  종료\x1b[0m"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn guide_leaves_the_status_row_free_and_respects_no_color() -> io::Result<()> {
        for (cols, rows) in [(1, 1), (3, 2), (15, 5), (40, 12), (72, 21), (120, 30)] {
            let mut output = Vec::new();
            draw(
                &mut output,
                cols,
                rows,
                ColorLevel::Monochrome,
                true,
                crate::UiLanguage::En,
            )?;
            let text = String::from_utf8_lossy(&output);
            assert!(!text.contains(&format!("\x1b[{rows};")));
            assert!(!text.contains("38;") && !text.contains("48;"));
            if rows >= 21 {
                for label in ["BROWSE", "TABS", "READER", "CONTROLS", "Ctrl-C", "Ctrl-L"] {
                    assert!(text.contains(label));
                }
            }
        }
        Ok(())
    }
}
