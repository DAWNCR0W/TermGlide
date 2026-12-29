//! Native image output. Capability hints are used only for interactive auto selection.
//! Explicit output to a file is never based on a terminal inherited through the environment.

use std::collections::HashMap;
use tg_core::{Cancellation, SystemClock};
use tg_terminal::{
    ExternalFrameDecodeLimits, ExternalFrameError, RgbaSurface, SurfaceError,
    TerminalTransactionControl, decode_external_frame_png_base64_controlled, kitty, sixel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsProtocol {
    Kitty,
    Sixel,
}

impl GraphicsProtocol {
    pub fn detect(environment: &HashMap<String, String>) -> Option<Self> {
        let term = environment.get("TERM")?.to_ascii_lowercase();
        if term.is_empty()
            || term == "dumb"
            || term.starts_with("screen")
            || term.starts_with("tmux")
            || ["TMUX", "STY", "NO_COLOR"]
                .iter()
                .any(|k| environment.contains_key(*k))
        {
            return None;
        }
        let program = environment
            .get("TERM_PROGRAM")
            .map(|s| s.to_ascii_lowercase());
        if term == "xterm-kitty"
            || term == "xterm-ghostty"
            || environment.contains_key("KITTY_WINDOW_ID")
            || matches!(program.as_deref(), Some("kitty" | "ghostty"))
        {
            Some(Self::Kitty)
        } else if term.contains("sixel")
            || matches!(term.as_str(), "mlterm" | "foot" | "foot-direct")
        {
            Some(Self::Sixel)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelSize {
    pub width: u32,
    pub height: u32,
}

impl PixelSize {
    pub fn terminal(columns: u16, rows: u16) -> Self {
        Self::from_window(columns, rows, crossterm::terminal::window_size().ok())
    }

    fn from_window(
        columns: u16,
        rows: u16,
        window: Option<crossterm::terminal::WindowSize>,
    ) -> Self {
        let (cw, ch) = window
            .filter(|w| w.columns > 0 && w.rows > 0)
            .map(|w| (w.width / w.columns, w.height / w.rows))
            .filter(|(w, h)| (2..=128).contains(w) && (4..=256).contains(h))
            .unwrap_or((8, 16));
        Self {
            width: (u32::from(columns) * u32::from(cw)).clamp(1, 4096),
            height: (u32::from(rows) * u32::from(ch)).clamp(1, 4096),
        }
    }
}

/// Sixel carries pixel dimensions and cannot ask the terminal to scale to a cell grid.
/// The normal display path consumes the decoded surface without a second allocation.
pub(crate) fn fit(source: RgbaSurface, pixels: PixelSize) -> Result<RgbaSurface, SurfaceError> {
    let PixelSize { width, height } = pixels;
    if width == 0 || height == 0 {
        return Err(SurfaceError::ZeroDimensions);
    }
    if width > 4096 || height > 4096 {
        return Err(SurfaceError::PixelLimit);
    }
    if source.width() == width && source.height() == height {
        return Ok(source);
    }
    let mut output = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        let row = (2 * y + 1) * source.height() / (height * 2) * source.width();
        for x in 0..width {
            let column = (2 * x + 1) * source.width() / (width * 2);
            output.push(source.pixels()[(row + column) as usize]);
        }
    }
    RgbaSurface::new(width, height, output)
}

/// One complete transfer at the current cursor, suitable for ANSI snapshots.
pub fn encode(
    protocol: GraphicsProtocol,
    png_base64: &str,
    image_id: u32,
    columns: u16,
    rows: u16,
    pixels: PixelSize,
    max_bytes: usize,
) -> Result<Vec<u8>, ExternalFrameError> {
    match protocol {
        GraphicsProtocol::Kitty => Ok(kitty::encode(
            png_base64, image_id, columns, rows, max_bytes,
        )?),
        GraphicsProtocol::Sixel => {
            let cancellation = Cancellation::new();
            let clock = SystemClock::default();
            let control = TerminalTransactionControl::new(&cancellation, &clock, None);
            let surface = decode_external_frame_png_base64_controlled(
                png_base64,
                ExternalFrameDecodeLimits::default(),
                &control,
            )?;
            Ok(sixel::encode(&fit(surface, pixels)?, max_bytes)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_detection_does_not_leak_into_multiplexers() {
        let mut env = HashMap::from([("TERM".to_string(), "xterm-kitty".to_string())]);
        assert_eq!(
            GraphicsProtocol::detect(&env),
            Some(GraphicsProtocol::Kitty)
        );
        env.insert("TMUX".into(), "session".into());
        assert_eq!(GraphicsProtocol::detect(&env), None);
        env.remove("TMUX");
        env.insert("TERM".into(), "foot".into());
        assert_eq!(
            GraphicsProtocol::detect(&env),
            Some(GraphicsProtocol::Sixel)
        );
        env.insert("TERM".into(), "xterm-256color".into());
        assert_eq!(GraphicsProtocol::detect(&env), None);
    }

    #[test]
    fn geometry_reserves_controls_and_falls_back_when_no_pixel_size_is_reported() {
        let size = Some(crossterm::terminal::WindowSize {
            columns: 100,
            rows: 30,
            width: 1000,
            height: 600,
        });
        assert_eq!(
            PixelSize::from_window(100, 28, size),
            PixelSize {
                width: 1000,
                height: 560
            }
        );
        assert_eq!(
            PixelSize::from_window(80, 23, None),
            PixelSize {
                width: 640,
                height: 368
            }
        );
    }
}
