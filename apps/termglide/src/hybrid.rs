//! Project visible text onto the same grid as a Chrome screenshot. Keep the pixels
//! for images, occluded text and runs that cannot fit without colliding.

use serde::Deserialize;
use tg_network::{CdpError, CdpTargetSession};
use tg_terminal::{Attributes, Cell, Color, Surface, SurfaceError};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const MAX_RUNS: usize = 2048;
const MAX_TEXT_BYTES: usize = 64 * 1024;

// Only collect public text nodes, labels and placeholders. In particular, never
// serialize a form value, an editable subtree, an attribute containing a URL,
// or the text of an invisible node. A Range follows the browser's line breaks.
const MEASURE: &str = r#"(() => {
    const width = window.innerWidth, height = window.innerHeight;
    const runs = [];
    if (!document.body || !width || !height) return {width, height, runs};
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
    const range = document.createRange();
    const styles = new WeakMap();
    const style = el => {
        if (!styles.has(el)) styles.set(el, getComputedStyle(el));
        return styles.get(el);
    };
    let remaining = 16384, measurements = 0;
    function colors(el) {
        const fg = style(el).webkitTextFillColor;
        let bg = null;
        let opacity = 0;
        for (let p = el, depth = 0; p && depth < 64; p = p.parentElement, depth++) {
            const s = style(p);
            if (s.backgroundImage !== 'none' || s.opacity !== '1' || s.filter !== 'none' ||
                s.mixBlendMode !== 'normal' || s.transform !== 'none') return null;
            if (opacity < 1 && s.backgroundColor !== 'rgba(0, 0, 0, 0)') {
                // A badge often uses a translucent tint over a solid page. Composite
                // in front-to-back order, retaining the page's actual theme.
                const match = /^rgba?\((\d+), (\d+), (\d+)(?:, ([\d.]+))?\)$/.exec(s.backgroundColor);
                if (!match) return null;
                const amount = (1 - opacity) * Number(match[4] ?? 1);
                if (!bg) bg = [0, 0, 0];
                for (let i = 0; i < 3; i++) bg[i] += amount * Number(match[i + 1]);
                opacity += amount;
            }
            if (!p.parentElement) {
                const channels = (bg || [0,0,0]).map(c => Math.round(c + 255 * (1 - opacity)));
                return [fg, 'rgb(' + channels.join(', ') + ')'];
            }
        }
        return null;
    }
    function visible(el, r) {
        if (r.width < 1 || r.height < 1 || r.x < 0 || r.y < 0 ||
            r.right > width || r.bottom > height) return false;
        // A one-character inline element can start at a fractional pixel. Probe
        // inside the glyph rather than rounding out to the neighboring element.
        const inset = Math.min(r.width / 2, Math.max(1.5, r.width * 0.05));
        for (const dx of [inset, r.width / 2, r.width - inset]) {
            const hit = document.elementFromPoint(r.x + dx, r.y + r.height / 2);
            if (hit !== el) return false;
        }
        return true;
    }
    function emit(el, r, text, palette, priority) {
        if (!text || runs.length >= 2048 || !visible(el, r)) return;
        const s = style(el);
        if (s.textTransform === 'uppercase') text = text.toUpperCase();
        if (s.textTransform === 'lowercase') text = text.toLowerCase();
        if (text.length > remaining) return;
        remaining -= text.length;
        runs.push({x:r.x, y:r.y, w:r.width, h:r.height, text:text.toWellFormed(),
            fg:palette[0], bg:palette[1], priority, bold:parseInt(s.fontWeight,10) >= 600});
    }
    for (let count = 0; count < 6000 && remaining > 0 && measurements < 4096; count++) {
        const node = walker.nextNode();
        if (!node) break;
        const field = node.nodeType === 1;
        if (field && !node.matches('input,textarea')) continue;
        const el = field ? node : node.parentElement;
        if (!el || el.isContentEditable || el.closest('script,style,svg,canvas,select,option,template,[hidden],[inert]')) continue;
        if (!el.checkVisibility({checkOpacity:true, checkVisibilityCSS:true, contentVisibilityAuto:true})) continue;
        const s = style(el);
        if (s.direction !== 'ltr' || s.writingMode !== 'horizontal-tb' || s.fontSize === '0px') continue;
        const palette = colors(el);
        if (!palette) continue;
        if (field) {
            if (!el.matches(':placeholder-shown') || !el.placeholder || el.type === 'password') continue;
            const bounds = el.getBoundingClientRect();
            const x = bounds.x + el.clientLeft + parseFloat(s.paddingLeft);
            const w = el.clientWidth - parseFloat(s.paddingLeft) - parseFloat(s.paddingRight);
            const h = Math.min(bounds.height, parseFloat(s.fontSize) * 1.2);
            const y = bounds.y + (bounds.height - h) / 2;
            const placeholder = getComputedStyle(el, '::placeholder');
            if (placeholder.opacity !== '1' || placeholder.visibility !== 'visible') continue;
            const label = el.placeholder.slice(0,256).trim().replace(/\s+/gu,' ');
            // Keep the label by the field's writing edge and preserve its borders.
            const labelW = Math.min(w, label.length * parseFloat(s.fontSize) * 0.65);
            const offset = s.textAlign === 'center' ? (w - labelW) / 2 :
                s.textAlign === 'right' || s.textAlign === 'end' ? w - labelW : 0;
            emit(el, new DOMRect(x + offset,y,labelW,h), label, [placeholder.color, palette[1]], 3);
            continue;
        }
        const priority = el.closest('a,button,label,[role=button]') ? 3 : el.closest('h1,h2,h3,h4,h5,h6') ? 2 : 1;
        const value = node.data.slice(0,8192);
        if (!value.trim()) continue;
        range.selectNodeContents(node);
        const bounds = range.getBoundingClientRect();
        if (bounds.bottom <= 0 || bounds.y >= height || bounds.right <= 0 || bounds.x >= width) continue;
        // A single range handles the common case. Split wrapped nodes into words
        // and join adjacent words on the same line to preserve normal spacing.
        const rects = range.getClientRects();
        if (rects.length === 1 && node.length === value.length &&
            rects[0].x >= 0 && rects[0].right <= width) {
            let box = rects[0];
            if (value.trim().length !== value.length) {
                range.setStart(node, value.length - value.trimStart().length);
                range.setEnd(node, value.trimEnd().length);
                box = range.getBoundingClientRect();
                measurements++;
            }
            emit(el, box, value.trim().replace(/\s+/gu,' '), palette, priority);
            continue;
        }
        let line = null;
        const flush = () => {
            if (line) emit(el, line.rect, line.text, palette, priority);
            line = null;
        };
        function add(start, end, text) {
            range.setStart(node,start);
            range.setEnd(node,end);
            measurements++;
            const parts = range.getClientRects();
            if (parts.length !== 1) return false;
            const r = parts[0];
            if (r.bottom <= 0 || r.y >= height || r.x < 0 || r.right > width) {
                flush();
                return true;
            }
            if (line && Math.abs(line.rect.y - r.y) < 1 && r.x >= line.rect.right - 1) {
                line.text += (start === line.end ? '' : ' ') + text;
                line.rect.width = r.right - line.rect.x;
                line.end = end;
            } else {
                flush();
                line = {rect:r,text,end};
            }
            return true;
        }
        for (const word of value.matchAll(/\S+/gu)) {
            if (measurements >= 4096 || remaining <= 0) break;
            const start = word.index;
            if (add(start,start + word[0].length,word[0])) continue;
            // CJK and URLs can wrap inside a word.
            let cursor = start;
            for (const ch of word[0]) {
                if (measurements >= 4096) break;
                add(cursor,cursor + ch.length,ch);
                cursor += ch.length;
            }
        }
        flush();
    }
    return {width, height, runs};
})()"#;

#[derive(Deserialize)]
pub(crate) struct TextLayer {
    width: u32,
    height: u32,
    runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    text: String,
    fg: String,
    bg: String,
    priority: u8,
    bold: bool,
}

impl TextLayer {
    pub(crate) async fn capture(page: &mut CdpTargetSession<'_>) -> Result<Self, CdpError> {
        let mut reply = page.runtime_evaluate(MEASURE, true).await?;
        if reply.exception_details.is_some() {
            return Err(CdpError::InvalidResponse("visible text geometry"));
        }
        let mut layer: Self = serde_json::from_value(reply.result["value"].take())
            .map_err(|_| CdpError::InvalidResponse("visible text geometry"))?;
        if layer.width == 0
            || layer.height == 0
            || layer.runs.len() > MAX_RUNS
            || layer.runs.iter().map(|run| run.text.len()).sum::<usize>() > MAX_TEXT_BYTES
        {
            return Err(CdpError::InvalidResponse("visible text bounds"));
        }
        layer
            .runs
            .sort_by_key(|run| std::cmp::Reverse(run.priority));
        Ok(layer)
    }

    pub(crate) fn overlay(&self, surface: &mut Surface) -> Result<(), SurfaceError> {
        if self.runs.is_empty() || surface.columns() == 0 || surface.rows() == 0 {
            return Ok(());
        }
        let cell_w = f64::from(self.width) / f64::from(surface.columns());
        let cell_h = f64::from(self.height) / f64::from(surface.rows());
        let mut occupied = vec![false; surface.cells().len()];
        for run in &self.runs {
            if ![run.x, run.y, run.w, run.h].iter().all(|v| v.is_finite())
                || run.x < 0.0
                || run.y < 0.0
                || run.w <= 0.0
                || run.h <= 0.0
                || run.x + run.w > f64::from(self.width)
                || run.y + run.h > f64::from(self.height)
                || run.text.chars().any(unsafe_character)
            {
                continue;
            }
            let (Some(fg), Some(bg)) = (color(&run.fg), color(&run.bg)) else {
                continue;
            };
            if fg == bg {
                continue;
            }
            let text = run.text.trim();
            let length = text.width();
            let columns = usize::from(surface.columns());
            if length == 0 || length > columns {
                continue;
            }
            let x = run.x / cell_w;
            let right = (run.x + run.w) / cell_w;
            let y = run.y / cell_h;
            let bottom = (run.y + run.h) / cell_h;
            let row = ((y + bottom) / 2.0).floor() as usize;
            // CJK glyphs and proportional fonts can need a few extra cells.
            // Expand around the measured center, never into an occupied run.
            let tolerance = ((right - x) * 0.15).clamp(2.0, 8.0);
            if length as f64 > right - x + tolerance || row >= usize::from(surface.rows()) {
                continue;
            }
            let start =
                (((x + right - length as f64) / 2.0).round() as usize).min(columns - length);
            let first = (x.floor() as usize).min(start);
            let last = (right.ceil() as usize).max(start + length).min(columns);
            let top = y.floor() as usize;
            let end = (bottom.ceil() as usize).min(usize::from(surface.rows()));
            if occupied[row * columns + start..row * columns + start + length]
                .iter()
                .any(|v| *v)
            {
                continue;
            }
            let mut cells = Vec::new();
            let mut valid = true;
            for grapheme in text.graphemes(true) {
                let Ok(mut cell) = Cell::new(grapheme) else {
                    valid = false;
                    break;
                };
                cell.foreground = fg;
                cell.background = bg;
                if run.bold {
                    cell.attributes = Attributes::BOLD;
                }
                cells.push((cell, grapheme.width()));
            }
            if !valid || cells.iter().map(|(_, w)| *w).sum::<usize>() != length {
                continue;
            }
            let blank = Cell {
                background: bg,
                ..Cell::default()
            };
            for r in top..end {
                // Two successive lines may share a raster row. Preserve the
                // neighboring text while clearing only uncovered pixels.
                let edge = if r != row && first > 0 && last < columns {
                    // A text box can touch a horizontal divider. If the same
                    // edge continues on both sides, restore it under the text.
                    let left = surface.get((first - 1) as u16, r as u16);
                    let right = surface.get(last as u16, r as u16);
                    left.filter(|cell| {
                        Some(*cell) == right
                            && matches!(cell.grapheme.as_str(), "▀" | "▄")
                            && (cell.foreground == bg || cell.background == bg)
                    })
                    .cloned()
                } else {
                    None
                };
                for c in first..last {
                    if occupied[r * columns + c]
                        || (r == row && (start..start + length).contains(&c))
                    {
                        continue;
                    }
                    let old = surface
                        .get(c as u16, r as u16)
                        .ok_or(SurfaceError::OutOfBounds)?;
                    if is_text_raster(old, fg, bg) {
                        surface.put_cell(
                            c as u16,
                            r as u16,
                            edge.as_ref().unwrap_or(&blank).clone(),
                        )?;
                    }
                }
            }
            occupied[row * columns + start..row * columns + start + length].fill(true);
            let mut column = start;
            for (cell, width) in cells {
                surface.put_cell(column as u16, row as u16, cell)?;
                column += width;
            }
        }
        Ok(())
    }
}

// A partly covered cell may contain a border or an icon. Anti-aliased text
// produces colors along the segment between the ink and the background.
fn is_text_raster(cell: &Cell, fg: Color, bg: Color) -> bool {
    let (Color::Rgb(fr, fg, fb), Color::Rgb(br, bg, bb)) = (fg, bg) else {
        return false;
    };
    let delta = [
        f32::from(fr) - f32::from(br),
        f32::from(fg) - f32::from(bg),
        f32::from(fb) - f32::from(bb),
    ];
    let norm = delta.iter().map(|d| d * d).sum::<f32>();
    [cell.foreground, cell.background].into_iter().all(|color| {
        let Color::Rgb(r, g, b) = color else {
            return color == Color::Default;
        };
        let sample = [
            f32::from(r) - f32::from(br),
            f32::from(g) - f32::from(bg),
            f32::from(b) - f32::from(bb),
        ];
        let amount =
            (sample.iter().zip(delta).map(|(s, d)| s * d).sum::<f32>() / norm).clamp(0., 1.);
        sample
            .iter()
            .zip(delta)
            .all(|(s, d)| (s - amount * d).abs() <= 18.)
    })
}

fn unsafe_character(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' |
        '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

fn color(css: &str) -> Option<Color> {
    let mut channels = css.strip_prefix("rgb(")?.strip_suffix(')')?.split(", ");
    let r = channels.next()?.parse().ok()?;
    let g = channels.next()?.parse().ok()?;
    let b = channels.next()?.parse().ok()?;
    channels.next().is_none().then_some(Color::Rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, x: f64, w: f64) -> Run {
        Run {
            x,
            y: 0.0,
            w,
            h: 15.0,
            text: text.into(),
            fg: "rgb(1, 2, 3)".into(),
            bg: "rgb(255, 255, 255)".into(),
            priority: 1,
            bold: true,
        }
    }

    #[test]
    fn rounding_the_background_does_not_hide_adjacent_inline_text() -> Result<(), SurfaceError> {
        let mut grid = Surface::new(12, 2, 24)?;
        let layer = TextLayer {
            width: 84,
            height: 30,
            runs: vec![
                run("abc", 0.0, 22.0),
                run("r", 22.0, 7.0),
                run("def", 29.0, 20.0),
            ],
        };
        layer.overlay(&mut grid)?;
        let row: String = grid.cells()[..7]
            .iter()
            .map(|c| c.grapheme.as_str())
            .collect();
        assert_eq!(row, "abcrdef");
        grid.validate()
    }

    #[test]
    fn preserves_graphics_outside_the_measured_rectangle() -> Result<(), SurfaceError> {
        let mut grid = Surface::new(12, 2, 24)?;
        grid.put_cell(0, 0, Cell::new("▛")?)?;
        let layer = TextLayer {
            width: 84,
            height: 30,
            runs: vec![run("한글 A", 14.0, 42.0), run("B", 14.0, 7.0)],
        };
        layer.overlay(&mut grid)?;
        grid.validate()?;
        assert_eq!(grid.get(0, 0).map(|cell| cell.grapheme.as_str()), Some("▛"));
        assert_eq!(
            grid.get(2, 0).map(|cell| cell.grapheme.as_str()),
            Some("한")
        );
        assert_eq!(grid.get(7, 0).map(|cell| cell.grapheme.as_str()), Some("A"));
        assert_eq!(
            grid.get(7, 0).map(|cell| cell.foreground),
            Some(Color::Rgb(1, 2, 3))
        );
        Ok(())
    }

    #[test]
    fn adjacent_text_lines_share_their_raster_boundary() -> Result<(), SurfaceError> {
        let mut grid = Surface::new(12, 2, 24)?;
        let mut first = run("한글", 7.0, 18.0);
        first.h = 19.0;
        let mut second = run("글", 7.0, 14.0);
        second.y = 13.0;
        let layer = TextLayer {
            width: 84,
            height: 30,
            runs: vec![first, second],
        };
        layer.overlay(&mut grid)?;
        grid.validate()?;
        assert_eq!(
            grid.get(0, 0).map(|cell| cell.grapheme.as_str()),
            Some("한")
        );
        assert_eq!(
            grid.get(1, 1).map(|cell| cell.grapheme.as_str()),
            Some("글")
        );
        Ok(())
    }

    #[test]
    fn removes_partial_text_rows_but_preserves_unrelated_pixels() -> Result<(), SurfaceError> {
        let mut grid = Surface::new(12, 3, 36)?;
        let mut line = run("Hello", 7.0, 35.0);
        line.y = 12.0;
        line.h = 22.0;
        let mut raster = Cell::new("▛")?;
        raster.foreground = Color::Rgb(128, 128, 128);
        raster.background = Color::Rgb(255, 255, 255);
        grid.put_cell(1, 0, raster.clone())?;
        grid.put_cell(1, 2, raster.clone())?;
        raster.foreground = Color::Rgb(255, 0, 0);
        grid.put_cell(2, 0, raster)?;
        TextLayer {
            width: 84,
            height: 45,
            runs: vec![line],
        }
        .overlay(&mut grid)?;
        assert_eq!(grid.get(1, 0).map(|cell| cell.grapheme.as_str()), Some(" "));
        assert_eq!(grid.get(1, 2).map(|cell| cell.grapheme.as_str()), Some(" "));
        assert_eq!(grid.get(2, 0).map(|cell| cell.grapheme.as_str()), Some("▛"));
        Ok(())
    }

    #[test]
    fn restores_continuous_dividers_beneath_text() -> Result<(), SurfaceError> {
        let mut grid = Surface::new(12, 3, 36)?;
        let mut line = run("Hello", 7.0, 35.0);
        line.h = 20.0;
        let mut border = Cell::new("▀")?;
        border.foreground = Color::Rgb(255, 255, 255);
        border.background = Color::Rgb(179, 179, 179);
        grid.put_cell(0, 1, border.clone())?;
        grid.put_cell(6, 1, border.clone())?;
        TextLayer {
            width: 84,
            height: 45,
            runs: vec![line],
        }
        .overlay(&mut grid)?;
        assert_eq!(grid.get(1, 1), Some(&border));
        assert_eq!(grid.get(5, 1), Some(&border));
        Ok(())
    }

    #[test]
    fn rejects_controls_transparency_and_clipped_runs() -> Result<(), SurfaceError> {
        let mut grid = Surface::new(12, 2, 24)?;
        let mut transparent = run("B", 7.0, 7.0);
        transparent.bg = "rgba(1, 2, 3, 0.5)".into();
        let layer = TextLayer {
            width: 84,
            height: 30,
            runs: vec![
                run("a\x1b", 0.0, 14.0),
                run("a\u{202e}", 0.0, 14.0),
                run("한", 77.0, 14.0),
                transparent,
            ],
        };
        layer.overlay(&mut grid)?;
        assert_eq!(grid, Surface::new(12, 2, 24)?);
        Ok(())
    }
}
