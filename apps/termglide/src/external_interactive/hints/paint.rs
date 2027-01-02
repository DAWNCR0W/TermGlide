//! Labels are local pixels or local cells. No overlay DOM or injected CSS,
//! and no assumption that a terminal displays text over a native image.
use tg_terminal::{Attributes, Cell, Color, Rgba, RgbaSurface, Surface, SurfaceError};

use super::Hints;

const INK: Rgba = rgb(17, 25, 39);
const GOLD: Rgba = rgb(255, 217, 74);
const ACTIVE: Rgba = rgb(92, 245, 210);

const fn rgb(red: u8, green: u8, blue: u8) -> Rgba {
    Rgba {
        red,
        green,
        blue,
        alpha: 255,
    }
}

fn color(pixel: Rgba) -> Color {
    Color::Rgb(pixel.red, pixel.green, pixel.blue)
}

impl Hints {
    pub(in crate::external_interactive) fn cells(
        &self,
        surface: &mut Surface,
        mono: bool,
    ) -> Result<(), SurfaceError> {
        for (i, mark) in self
            .marks
            .iter()
            .enumerate()
            .filter(|(_, m)| self.visible(m))
        {
            let active = self.selected == Some(i);
            let background = if active { ACTIVE } else { GOLD };
            let mut attributes = Attributes::BOLD;
            if active {
                attributes |= Attributes::UNDERLINE;
            }
            if mono {
                attributes |= Attributes::REVERSE;
            }
            let badge = format!(" {} ", mark.code);
            for (j, letter) in badge.chars().enumerate() {
                surface.put_cell(
                    mark.x + j as u16,
                    mark.y,
                    Cell {
                        grapheme: letter.to_string(),
                        foreground: color(INK),
                        background: color(background),
                        attributes,
                        ..Cell::default()
                    },
                )?;
            }
        }
        Ok(())
    }

    pub(in crate::external_interactive) fn pixels(
        &self,
        surface: &mut RgbaSurface,
        columns: u16,
        rows: u16,
    ) {
        let width = surface.width() as usize;
        let height = surface.height() as usize;
        let pixels = surface.pixels_mut();
        for (i, mark) in self
            .marks
            .iter()
            .enumerate()
            .filter(|(_, m)| self.visible(m))
        {
            let fill = if self.selected == Some(i) {
                ACTIVE
            } else {
                GOLD
            };
            let x = usize::from(mark.x) * width / usize::from(columns);
            let y = usize::from(mark.y) * height / usize::from(rows);
            let right = (usize::from(mark.x) + mark.code.len() + 2) * width / usize::from(columns);
            let bottom = (usize::from(mark.y) + 1) * height / usize::from(rows);
            let length = 6 * mark.code.len() - 1;
            let scale = ((right - x).saturating_sub(2) / length)
                .min((bottom - y).saturating_sub(2) / 7)
                .max(1);
            let inset = (right - x).saturating_sub(length * scale) / 2;
            let pad = (bottom - y).saturating_sub(7 * scale) / 2;
            for py in y..bottom {
                for px in x..right {
                    let row = (py - y).checked_sub(pad).map(|r| r / scale);
                    let col = (px - x).checked_sub(inset).map(|c| c / scale);
                    let ink = match (col, row) {
                        (Some(c), Some(r)) if r < 7 && c < length && c % 6 < 5 => {
                            let letter = mark.code.as_bytes()[c / 6];
                            glyph(letter)[r] & (16 >> (c % 6)) != 0
                        }
                        _ => false,
                    };
                    let edge = px == x || px + 1 == right || py == y || py + 1 == bottom;
                    pixels[py * width + px] = if ink || edge { INK } else { fill };
                }
            }
        }
    }
}

// Five by seven bitmap for the small keyboard alphabet.
fn glyph(key: u8) -> [u8; 7] {
    match key {
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'S' => [15, 16, 16, 14, 1, 1, 30],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'F' => [31, 16, 16, 30, 16, 16, 16],
        b'J' => [7, 2, 2, 2, 2, 18, 12],
        b'K' => [17, 18, 20, 24, 20, 18, 17],
        b'L' => [16, 16, 16, 16, 16, 16, 31],
        b'G' => [14, 17, 16, 23, 17, 17, 14],
        b'V' => [17, 17, 17, 17, 17, 10, 4],
        b'Q' => [14, 17, 17, 17, 21, 18, 13],
        b'W' => [17, 17, 17, 21, 21, 21, 10],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'Y' => [17, 17, 10, 4, 4, 4, 4],
        b'I' => [14, 4, 4, 4, 4, 4, 14],
        _ => [0; 7],
    }
}
