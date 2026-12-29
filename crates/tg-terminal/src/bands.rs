//! Incremental image output. Only the visible page is retained. Row boundaries
//! are computed from the original geometry to avoid cumulative rounding errors.

use base64::{Engine as _, engine::general_purpose::STANDARD};

use crate::{Rgba, RgbaSurface, SurfaceError, kitty, sixel};

const MAX_BANDS: usize = 32;
const TARGET_HEIGHT: usize = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Kitty,
    Sixel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    width: u32,
    height: u32,
    columns: u16,
    rows: u16,
    bands: usize,
}

impl Geometry {
    fn new(source: &RgbaSurface, columns: u16, rows: u16) -> Result<Self, SurfaceError> {
        let (width, height) = (source.width(), source.height());
        if width == 0 || height == 0 || columns == 0 || rows == 0 {
            return Err(SurfaceError::ZeroDimensions);
        }
        if width > 4096 || height > 4096 {
            return Err(SurfaceError::PixelLimit);
        }
        // If a single terminal row spans less than one pixel, the entire
        // viewport must be one placement to avoid zero-height images.
        let bands = if height < u32::from(rows) {
            1
        } else {
            (height as usize)
                .div_ceil(TARGET_HEIGHT)
                .min(MAX_BANDS)
                .min(rows.into())
        };
        Ok(Self {
            width,
            height,
            columns,
            rows,
            bands,
        })
    }

    fn boundary(self, index: usize) -> (u16, usize) {
        let row = index * usize::from(self.rows) / self.bands;
        let pixel = row * self.height as usize / usize::from(self.rows);
        (row as u16, pixel * self.width as usize)
    }
}

pub struct BandRenderer {
    protocol: Protocol,
    image_id: u32,
    geometry: Option<Geometry>,
    previous: Vec<Rgba>,
}

impl BandRenderer {
    /// Kitty reserves up to 32 consecutive image IDs starting at image_id.
    pub fn new(protocol: Protocol, image_id: u32) -> Self {
        Self {
            protocol,
            image_id,
            geometry: None,
            previous: Vec::new(),
        }
    }

    fn erase(&self) -> Vec<u8> {
        let Some(geometry) = self.geometry else {
            return Vec::new();
        };
        match self.protocol {
            Protocol::Kitty => (0..geometry.bands)
                .flat_map(|index| kitty::delete(self.image_id + index as u32))
                .collect(),
            Protocol::Sixel => b"\x1b[2J\x1b[H".to_vec(),
        }
    }

    /// Remove the previous page and release its pixel buffer.
    pub fn reset(&mut self) -> Vec<u8> {
        let bytes = self.erase();
        self.geometry = None;
        self.previous = Vec::new();
        bytes
    }

    /// Return a complete update, including absolute cursor positions. An
    /// encoding failure leaves the previous page available for a retry.
    pub fn render(
        &mut self,
        source: &RgbaSurface,
        columns: u16,
        rows: u16,
        max_bytes: usize,
    ) -> Result<Vec<u8>, SurfaceError> {
        let geometry = Geometry::new(source, columns, rows)?;
        if self.protocol == Protocol::Kitty
            && (self.image_id == 0
                || self
                    .image_id
                    .checked_add(geometry.bands as u32 - 1)
                    .is_none())
        {
            return Err(SurfaceError::InvalidImage);
        }
        let resized = self.geometry != Some(geometry);
        let mut changed = Vec::new();
        for index in 0..geometry.bands {
            let (_, start) = geometry.boundary(index);
            let (_, end) = geometry.boundary(index + 1);
            if resized || source.pixels()[start..end] != self.previous[start..end] {
                changed.push(index);
            }
        }
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = if resized { self.erase() } else { Vec::new() };
        if self.protocol == Protocol::Sixel && changed.len() == geometry.bands {
            // A shared palette avoids color seams on a full-page update.
            out.extend_from_slice(b"\x1b[1;1H");
            let budget = max_bytes
                .checked_sub(out.len())
                .ok_or(SurfaceError::OutputLimit)?;
            out.extend(sixel::encode(source, budget)?);
        } else {
            for &index in &changed {
                let (row, start) = geometry.boundary(index);
                let (next_row, end) = geometry.boundary(index + 1);
                let pixels = &source.pixels()[start..end];
                let height = (pixels.len() / geometry.width as usize) as u32;
                out.extend_from_slice(format!("\x1b[{};1H", row + 1).as_bytes());
                let budget = max_bytes
                    .checked_sub(out.len())
                    .ok_or(SurfaceError::OutputLimit)?;
                let frame = match self.protocol {
                    Protocol::Kitty => {
                        let png = encode_png(geometry.width, height, pixels)?;
                        kitty::encode(
                            &png,
                            self.image_id + index as u32,
                            columns,
                            next_row - row,
                            budget,
                        )?
                    }
                    Protocol::Sixel => {
                        let band = RgbaSurface::new(geometry.width, height, pixels.to_vec())?;
                        sixel::encode(&band, budget)?
                    }
                };
                out.extend(frame);
            }
        }
        if resized {
            self.previous = source.pixels().to_vec();
            self.geometry = Some(geometry);
        } else {
            for index in changed {
                let (_, start) = geometry.boundary(index);
                let (_, end) = geometry.boundary(index + 1);
                self.previous[start..end].copy_from_slice(&source.pixels()[start..end]);
            }
        }
        Ok(out)
    }
}

fn encode_png(width: u32, height: u32, pixels: &[Rgba]) -> Result<String, SurfaceError> {
    let mut bytes = Vec::with_capacity(pixels.len() * 4);
    for pixel in pixels {
        bytes.extend_from_slice(&[pixel.red, pixel.green, pixel.blue, pixel.alpha]);
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgba);
    // Repeated patterns in text and UI elements benefit from the longer
    // match window. A fixed filter avoids testing every filter per row.
    encoder.set_compression(png::Compression::Balanced);
    encoder.set_filter(png::Filter::Sub);
    let mut writer = encoder
        .write_header()
        .map_err(|_| SurfaceError::InvalidImage)?;
    writer
        .write_image_data(&bytes)
        .map_err(|_| SurfaceError::InvalidImage)?;
    writer.finish().map_err(|_| SurfaceError::InvalidImage)?;
    Ok(STANDARD.encode(png))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(height: u32) -> Result<RgbaSurface, SurfaceError> {
        RgbaSurface::new(
            64,
            height,
            vec![
                Rgba {
                    red: 25,
                    green: 40,
                    blue: 90,
                    alpha: 255
                };
                64 * height as usize
            ],
        )
    }

    #[test]
    fn sparse_updates_are_atomic_and_smaller_than_full_frames() -> Result<(), SurfaceError> {
        for protocol in [Protocol::Kitty, Protocol::Sixel] {
            let mut renderer = BandRenderer::new(protocol, 100);
            let mut source = page(384)?;
            let initial = renderer.render(&source, 8, 24, usize::MAX)?;
            assert!(renderer.render(&source, 8, 24, 0)?.is_empty());
            source.pixels[64 * 119].red = 240;
            assert!(matches!(
                renderer.render(&source, 8, 24, 1),
                Err(SurfaceError::OutputLimit)
            ));
            let sparse = renderer.render(&source, 8, 24, usize::MAX)?;
            assert!(sparse.starts_with(b"\x1b[7;1H"));
            assert!(sparse.len() < initial.len());
            assert!(renderer.render(&source, 8, 24, 0)?.is_empty());
            source.pixels[64 * 119].red = 25;
            let restored = renderer.render(&source, 8, 24, usize::MAX)?;
            source.pixels[64 * 119].red = 240;
            assert!(matches!(
                renderer.render(&source, 8, 24, sparse.len() - 1),
                Err(SurfaceError::OutputLimit)
            ));
            assert_eq!(renderer.render(&source, 8, 24, sparse.len())?, sparse);
            assert_ne!(sparse, restored);
            assert!(!renderer.reset().is_empty());
            assert!(renderer.reset().is_empty());
        }
        Ok(())
    }

    #[test]
    fn kitty_resize_releases_old_ids_and_preserves_all_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut renderer = BandRenderer::new(Protocol::Kitty, 100);
        let mut source = page(211)?;
        for (index, pixel) in source.pixels.iter_mut().enumerate() {
            pixel.red = (index / 64) as u8;
        }
        let initial = renderer.render(&source, 8, 17, usize::MAX)?;
        let mut decoded = Vec::new();
        let mut payload = String::new();
        for packet in std::str::from_utf8(&initial)?.split_terminator("\x1b\\") {
            let (header, data) = packet.rsplit_once(";").ok_or("missing payload")?;
            payload.push_str(data);
            if header.contains("m=1") {
                continue;
            }
            let png = STANDARD.decode(&payload)?;
            payload.clear();
            let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info()?;
            let mut bytes = vec![0; reader.output_buffer_size().ok_or("invalid size")?];
            reader.next_frame(&mut bytes)?;
            decoded.extend(bytes.chunks_exact(4).map(|p| Rgba {
                red: p[0],
                green: p[1],
                blue: p[2],
                alpha: p[3],
            }));
        }
        assert_eq!(decoded, source.pixels());
        let small = page(2)?;
        assert!(matches!(
            renderer.render(&small, 8, 24, 2),
            Err(SurfaceError::OutputLimit)
        ));
        assert!(renderer.render(&source, 8, 17, 0)?.is_empty());
        let resized = renderer.render(&small, 8, 24, usize::MAX)?;
        let deleted: Vec<u8> = (100..103).flat_map(kitty::delete).collect();
        assert!(resized.starts_with(&deleted));
        assert!(std::str::from_utf8(&resized)?.contains(",c=8,r=24,"));
        assert_eq!(renderer.reset(), kitty::delete(100));
        Ok(())
    }

    #[test]
    fn rejects_invalid_geometry_and_id_overflow() -> Result<(), SurfaceError> {
        let source = page(384)?;
        let mut renderer = BandRenderer::new(Protocol::Kitty, u32::MAX);
        assert!(matches!(
            renderer.render(&source, 8, 24, usize::MAX),
            Err(SurfaceError::InvalidImage)
        ));
        assert!(matches!(
            renderer.render(&source, 0, 24, usize::MAX),
            Err(SurfaceError::ZeroDimensions)
        ));
        assert!(matches!(
            renderer.render(&page(4097)?, 8, 24, usize::MAX),
            Err(SurfaceError::PixelLimit)
        ));
        assert!(renderer.reset().is_empty());
        Ok(())
    }
}
