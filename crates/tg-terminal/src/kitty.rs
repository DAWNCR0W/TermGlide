//! Direct Kitty graphics transfers for Chrome PNG screenshots.
//!
//! Reuse the browser's base64 payload and avoid a full pixel buffer. The terminal
//! decodes the PNG after receiving the final chunk.

use base64::{Engine as _, engine::general_purpose::STANDARD};

use crate::{ExternalFrameDecodeLimits, SurfaceError};

const CHUNK: usize = 4096;
const TERMINATOR: &[u8] = b"\x1b\\";

/// Transmit and place an image at the current cursor. Reuse a nonzero ID for
/// successive frames in the same viewport. The caller owns cursor positioning.
pub fn encode(
    png_base64: &str,
    image_id: u32,
    columns: u16,
    rows: u16,
    max_output_bytes: usize,
) -> Result<Vec<u8>, SurfaceError> {
    if image_id == 0 {
        return Err(SurfaceError::InvalidImage);
    }
    if columns == 0 || rows == 0 {
        return Err(SurfaceError::ZeroDimensions);
    }
    let payload = png_base64.as_bytes();
    let chunks = payload.len().div_ceil(CHUNK);
    let header = format!(
        "\x1b_Ga=T,f=100,t=d,i={image_id},p=1,c={columns},r={rows},C=1,q=2,m={};",
        u8::from(chunks > 1)
    );
    const CHUNK_OVERHEAD: usize = b"\x1b_Gm=0,q=2;".len() + TERMINATOR.len();
    let size = payload
        .len()
        .checked_add(header.len() + TERMINATOR.len())
        .and_then(|n| n.checked_add(chunks.saturating_sub(1) * CHUNK_OVERHEAD))
        .ok_or(SurfaceError::DimensionOverflow)?;
    if size > max_output_bytes {
        return Err(SurfaceError::OutputLimit);
    }
    validate_png(png_base64)?;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(header.as_bytes());
    for (index, chunk) in payload.chunks(CHUNK).enumerate() {
        if index > 0 {
            if index + 1 == chunks {
                out.extend_from_slice(b"\x1b_Gm=0,q=2;");
            } else {
                out.extend_from_slice(b"\x1b_Gm=1,q=2;");
            }
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(TERMINATOR);
    }
    Ok(out)
}

/// Free only the specified image and its placements. Zero never selects all images.
pub fn delete(image_id: u32) -> Vec<u8> {
    if image_id == 0 {
        return Vec::new();
    }
    format!("\x1b_Ga=d,d=I,i={image_id},q=2;\x1b\\").into_bytes()
}

/// Read the PNG signature and IHDR dimensions from the first 32 base64 bytes.
pub fn dimensions(png_base64: &str) -> Result<(u32, u32), SurfaceError> {
    let mut start = [0; 24];
    let prefix = png_base64
        .as_bytes()
        .get(..32)
        .ok_or(SurfaceError::InvalidImage)?;
    STANDARD
        .decode_slice(prefix, &mut start)
        .map_err(|_| SurfaceError::InvalidImage)?;
    if !start.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return Err(SurfaceError::InvalidImage);
    }
    let width = u32::from_be_bytes([start[16], start[17], start[18], start[19]]);
    let height = u32::from_be_bytes([start[20], start[21], start[22], start[23]]);
    if width == 0 || height == 0 {
        return Err(SurfaceError::ZeroDimensions);
    }
    Ok((width, height))
}

fn validate_png(png_base64: &str) -> Result<(), SurfaceError> {
    let limits = ExternalFrameDecodeLimits::BROWSER_DEFAULT;
    let payload = png_base64.as_bytes();
    if payload.len() > limits.max_base64_bytes {
        return Err(SurfaceError::OutputLimit);
    }
    if payload.len() < 76 || !payload.len().is_multiple_of(4) {
        return Err(SurfaceError::InvalidImage);
    }
    let (width, height) = dimensions(png_base64)?;
    if width > limits.max_width || height > limits.max_height {
        return Err(SurfaceError::PixelLimit);
    }
    // Reject escape sequences, embedded padding and noncanonical trailing bits.
    // Only the prefix and suffix need decoding to check the PNG envelope.
    let (body, tail) = payload.split_at(payload.len() - 20);
    if !body
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return Err(SurfaceError::InvalidImage);
    }
    let mut end = [0; 15];
    let count = STANDARD
        .decode_slice(tail, &mut end)
        .map_err(|_| SurfaceError::InvalidImage)?;
    if !end[..count].ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") {
        return Err(SurfaceError::InvalidImage);
    }
    if body.len() / 4 * 3 + count > limits.max_png_bytes {
        return Err(SurfaceError::OutputLimit);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn png(text_len: usize) -> Result<Vec<u8>, png::EncodingError> {
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header()?;
        let mut text = b"Note\0".to_vec();
        text.resize(text.len() + text_len, b'a');
        writer.write_chunk(png::chunk::tEXt, &text)?;
        writer.write_image_data(&[255, 0, 0, 0, 255, 0])?;
        writer.finish()?;
        Ok(data)
    }

    #[test]
    fn one_placement_and_scoped_cleanup() -> TestResult {
        let image = STANDARD.encode(png(0)?);
        assert_eq!(dimensions(&image)?, (2, 1));
        let expected = format!("\x1b_Ga=T,f=100,t=d,i=23,p=1,c=80,r=24,C=1,q=2,m=0;{image}\x1b\\");
        assert_eq!(
            encode(&image, 23, 80, 24, expected.len())?,
            expected.as_bytes()
        );
        assert_eq!(delete(23), b"\x1b_Ga=d,d=I,i=23,q=2;\x1b\\");
        assert!(delete(0).is_empty());
        assert!(encode(&image, 0, 1, 1, usize::MAX).is_err());
        assert!(encode(&image, 1, 0, 1, usize::MAX).is_err());
        assert!(encode(&image, 1, 1, 0, usize::MAX).is_err());
        Ok(())
    }

    #[test]
    fn chunk_boundaries_round_trip_and_count_every_control_byte() -> TestResult {
        let base = png(0)?.len();
        for bytes in [3071, 3072, 3073, 6144, 6145, 12000] {
            let original = png(bytes - base)?;
            let image = STANDARD.encode(&original);
            let output = encode(&image, u32::MAX, 100, 29, usize::MAX)?;
            let count = image.len().div_ceil(CHUNK);
            let packet = std::str::from_utf8(&output)?;
            let mut joined = String::new();
            for (index, part) in packet.split_terminator("\x1b\\").enumerate() {
                let (control, data) = part.split_once(';').ok_or("missing separator")?;
                let more = u8::from(index + 1 < count);
                if index == 0 {
                    assert_eq!(
                        control,
                        format!("\x1b_Ga=T,f=100,t=d,i=4294967295,p=1,c=100,r=29,C=1,q=2,m={more}")
                    );
                } else {
                    assert_eq!(control, format!("\x1b_Gm={more},q=2"));
                }
                assert!(!data.is_empty() && data.len() <= CHUNK);
                if more == 1 {
                    assert_eq!(data.len(), CHUNK);
                }
                joined.push_str(data);
            }
            assert!(packet.ends_with("\x1b\\"));
            assert_eq!(STANDARD.decode(joined)?, original);
            assert_eq!(encode(&image, u32::MAX, 100, 29, output.len())?, output);
            assert!(matches!(
                encode(&image, u32::MAX, 100, 29, output.len() - 1),
                Err(SurfaceError::OutputLimit)
            ));
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_data_and_terminal_controls() -> TestResult {
        let mut original = png(4096)?;
        let image = STANDARD.encode(&original);
        let corrupt = |offset: usize, value: &str| {
            let mut bad = image.clone();
            bad.replace_range(offset..offset + 4, value);
            bad
        };
        for bad in [
            "".to_owned(),
            image[..32].to_owned(),
            image[..image.len() - 4].to_owned(),
            corrupt(4096, "\x1b\\\x1b_"),
            corrupt(48, "===="),
            corrupt(4096, "한!"),
        ] {
            assert!(matches!(
                encode(&bad, 1, 1, 1, usize::MAX),
                Err(SurfaceError::InvalidImage)
            ));
        }
        original[16..20].copy_from_slice(&4097u32.to_be_bytes());
        assert!(matches!(
            encode(&STANDARD.encode(original), 1, 1, 1, usize::MAX),
            Err(SurfaceError::PixelLimit)
        ));
        Ok(())
    }
}
