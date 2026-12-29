//! DEC SIXEL, with square pixels and one opaque color per source pixel.
//! https://vt100.net/docs/vt3xx-gp/chapter14.html

use crate::{Rgba, RgbaSurface, SurfaceError, append_bounded};

const COLORS: usize = 256;
const BINS: usize = 32 * 32 * 32;
const MAX_DIMENSION: u32 = 4096;
const MAX_PIXELS: usize = 16 * 1024 * 1024;

type Color = [u8; 3];

fn rgb(pixel: Rgba) -> Color {
    if pixel.alpha == 255 {
        [pixel.red, pixel.green, pixel.blue]
    } else {
        pixel.flatten().into()
    }
}

fn bin([r, g, b]: Color) -> usize {
    (usize::from(r >> 3) << 10) | (usize::from(g >> 3) << 5) | usize::from(b >> 3)
}

#[derive(Default, Clone)]
struct Sample {
    count: u32,
    sums: [u32; 3],
}

impl Sample {
    fn add(&mut self, color: Color) {
        self.count += 1;
        for (sum, component) in self.sums.iter_mut().zip(color) {
            *sum += u32::from(component);
        }
    }

    fn mean(&self) -> Color {
        self.sums
            .map(|sum| ((sum + self.count / 2) / self.count) as u8)
    }
}

struct Point {
    key: usize,
    color: Color,
    count: u32,
}

// Median cut on occupied bins. Split the box with the largest population-
// weighted spread, keeping narrow grayscale ramps sharp on text-heavy pages.
struct Group<'a> {
    points: &'a mut [Point],
    axis: usize,
    score: u64,
    count: u32,
}

impl<'a> Group<'a> {
    fn new(points: &'a mut [Point]) -> Self {
        let mut low = [255; 3];
        let mut high = [0; 3];
        let mut count = 0;
        for point in points.iter() {
            count += point.count;
            for i in 0..3 {
                low[i] = low[i].min(point.color[i]);
                high[i] = high[i].max(point.color[i]);
            }
        }
        let spread = [0, 1, 2].map(|i| u64::from(high[i] - low[i]));
        let axis = (0..3).max_by_key(|&i| spread[i]).unwrap_or(0);
        let score = u64::from(count) * spread[axis].pow(2);
        Self {
            points,
            axis,
            score,
            count,
        }
    }

    fn split(self) -> (Self, Self) {
        let axis = self.axis;
        self.points.sort_unstable_by_key(|point| point.color[axis]);
        let mut sum = 0;
        let mut middle = 0;
        for point in self.points.iter().take(self.points.len() - 1) {
            sum += point.count;
            middle += 1;
            if sum >= self.count / 2 {
                break;
            }
        }
        let (a, b) = self.points.split_at_mut(middle);
        (Self::new(a), Self::new(b))
    }
}

fn palette(pixels: &[Rgba]) -> (Vec<Color>, Vec<u8>) {
    let mut samples = vec![Sample::default(); BINS];
    for &pixel in pixels {
        let color = rgb(pixel);
        samples[bin(color)].add(color);
    }
    let mut points: Vec<_> = samples
        .iter()
        .enumerate()
        .filter(|(_, sample)| sample.count != 0)
        .map(|(key, sample)| Point {
            key,
            color: sample.mean(),
            count: sample.count,
        })
        .collect();
    let mut indices = vec![0; BINS];
    if points.len() <= COLORS {
        for (index, point) in points.iter().enumerate() {
            indices[point.key] = index as u8;
        }
        return (points.iter().map(|point| point.color).collect(), indices);
    }
    let mut groups = vec![Group::new(&mut points)];
    while groups.len() < COLORS {
        let Some(index) = (0..groups.len()).max_by_key(|&i| groups[i].score) else {
            break;
        };
        if groups[index].score == 0 {
            break;
        }
        let (a, b) = groups.swap_remove(index).split();
        groups.extend([a, b]);
    }

    let mut colors = Vec::with_capacity(groups.len());
    for group in groups {
        let mut total = Sample::default();
        for point in group.points {
            indices[point.key] = colors.len() as u8;
            let sample = &samples[point.key];
            total.count += sample.count;
            for (sum, value) in total.sums.iter_mut().zip(sample.sums) {
                *sum += value;
            }
        }
        colors.push(total.mean());
    }
    (colors, indices)
}

fn run(out: &mut Vec<u8>, mut count: usize, mask: u8, limit: usize) -> Result<(), SurfaceError> {
    // Some terminals cap the repeat count at 255.
    while count >= 4 {
        let repeat = count.min(255);
        // Encode the decimal count on the stack. Sparse photos can contain
        // thousands of gaps between successive pixels of the same color.
        let mut buffer = [b'!'; 5];
        let mut start = 3;
        let mut n = repeat;
        while n > 0 {
            buffer[start] = b'0' + (n % 10) as u8;
            n /= 10;
            start -= 1;
        }
        buffer[4] = b'?' + mask;
        append_bounded(out, &buffer[start..], limit)?;
        count -= repeat;
    }
    if count > 0 {
        append_bounded(out, &[b'?' + mask; 3][..count], limit)?;
    }
    Ok(())
}

/// Encode a complete Sixel DCS. Alpha uses the same white background as
/// cell projection. The caller positions the cursor and handles screen updates.
pub fn encode(surface: &RgbaSurface, max_output_bytes: usize) -> Result<Vec<u8>, SurfaceError> {
    let (width, height) = (surface.width(), surface.height());
    if width == 0 || height == 0 {
        return Err(SurfaceError::ZeroDimensions);
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION || surface.pixels().len() > MAX_PIXELS {
        return Err(SurfaceError::PixelLimit);
    }
    let limit = max_output_bytes;
    let mut out = Vec::new();
    append_bounded(
        &mut out,
        format!("\x1bP0;1;0q\"1;1;{width};{height}").as_bytes(),
        limit,
    )?;
    let (colors, indices) = palette(surface.pixels());
    for (index, color) in colors.iter().enumerate() {
        let [r, g, b] = color.map(|v| (u16::from(v) * 100 + 127) / 255);
        append_bounded(
            &mut out,
            format!("#{index};2;{r};{g};{b}").as_bytes(),
            limit,
        )?;
    }

    // Store only the occupied columns per color. Each band has at most
    // six entries per column, regardless of the size of the palette.
    let selectors: Vec<_> = (0..colors.len()).map(|index| format!("#{index}")).collect();
    let width = width as usize;
    let mut planes = vec![Vec::<(u16, u8)>::new(); colors.len()];
    for (band, pixels) in surface.pixels().chunks(width * 6).enumerate() {
        if band != 0 {
            append_bounded(&mut out, b"-", limit)?;
        }
        for x in 0..width {
            for (bit, row) in pixels.chunks_exact(width).enumerate() {
                let plane = &mut planes[usize::from(indices[bin(rgb(row[x]))])];
                if let Some((last, mask)) = plane.last_mut()
                    && usize::from(*last) == x
                {
                    *mask |= 1 << bit;
                } else {
                    plane.push((x as u16, 1 << bit));
                }
            }
        }
        let mut first = true;
        for (index, plane) in planes.iter_mut().enumerate() {
            if plane.is_empty() {
                continue;
            }
            if !first {
                append_bounded(&mut out, b"$", limit)?;
            }
            first = false;
            append_bounded(&mut out, selectors[index].as_bytes(), limit)?;
            let mut x = 0;
            let mut mask = 0;
            let mut count = 0;
            for (column, bits) in plane.drain(..) {
                let column = usize::from(column);
                if column != x || bits != mask {
                    run(&mut out, count, mask, limit)?;
                    run(&mut out, column - x, 0, limit)?;
                    count = 0;
                    mask = bits;
                }
                count += 1;
                x = column + 1;
            }
            run(&mut out, count, mask, limit)?;
        }
    }
    append_bounded(&mut out, b"\x1b\\", limit)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(red: u8, green: u8, blue: u8) -> Rgba {
        Rgba {
            red,
            green,
            blue,
            alpha: 255,
        }
    }

    #[test]
    fn solid_bands_use_bounded_repeats_and_exact_raster_dimensions() -> Result<(), SurfaceError> {
        let image = RgbaSurface::new(600, 7, vec![pixel(255, 0, 0); 4200])?;
        let bytes = encode(&image, 128)?;
        assert_eq!(
            bytes,
            b"\x1bP0;1;0q\"1;1;600;7#0;2;100;0;0#0!255~!255~!90~-#0!255@!255@!90@\x1b\\"
        );
        assert_eq!(encode(&image, bytes.len())?, bytes);
        assert!(matches!(
            encode(&image, bytes.len() - 1),
            Err(SurfaceError::OutputLimit)
        ));
        Ok(())
    }

    #[test]
    fn sparse_planes_preserve_their_offsets_and_bit_order() -> Result<(), SurfaceError> {
        let black = pixel(0, 0, 0);
        let white = Rgba::TRANSPARENT;
        let image = RgbaSurface::new(3, 2, vec![black, black, white, white, black, black])?;
        assert_eq!(
            encode(&image, 128)?,
            b"\x1bP0;1;0q\"1;1;3;2#0;2;0;0;0#1;2;100;100;100#0@BA$#1A?@\x1b\\"
        );
        Ok(())
    }

    #[test]
    fn adaptive_palette_is_deterministic_and_bounded() -> Result<(), SurfaceError> {
        let pixels = (0..32768)
            .map(|i| {
                pixel(
                    (i >> 10) as u8 * 8,
                    (i >> 5 & 31) as u8 * 8,
                    (i & 31) as u8 * 8,
                )
            })
            .collect();
        let image = RgbaSurface::new(256, 128, pixels)?;
        let bytes = encode(&image, 1 << 20)?;
        assert_eq!(bytes, encode(&image, bytes.len())?);
        assert_eq!(
            bytes.windows(3).filter(|seq| *seq == b";2;").count(),
            COLORS
        );
        assert!(matches!(encode(&image, 0), Err(SurfaceError::OutputLimit)));
        Ok(())
    }

    #[test]
    fn rejects_empty_and_oversize_rasters() -> Result<(), SurfaceError> {
        let empty = RgbaSurface::new(0, 0, vec![])?;
        assert!(matches!(
            encode(&empty, usize::MAX),
            Err(SurfaceError::ZeroDimensions)
        ));
        let large = RgbaSurface::new(4097, 1, vec![Rgba::TRANSPARENT; 4097])?;
        assert!(matches!(
            encode(&large, usize::MAX),
            Err(SurfaceError::PixelLimit)
        ));
        Ok(())
    }
}
