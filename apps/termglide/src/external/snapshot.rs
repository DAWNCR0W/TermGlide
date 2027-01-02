//! PNG capture keeps Chrome's original encoded data. Limit the requested
//! raster before asking Chrome for it, then validate the actual result too.
use serde_json::json;
use tg_core::{Cancellation, SystemClock};
use tg_network::{CdpError, CdpTargetSession};
use tg_terminal::{ExternalFrameDecodeLimits, TerminalTransactionControl, validated_external_png};

use super::{ExternalError, ExternalRenderRequest};

const SIDE: u32 = 16_384;
const LIMITS: ExternalFrameDecodeLimits = ExternalFrameDecodeLimits {
    max_width: SIDE,
    max_height: SIDE,
    ..ExternalFrameDecodeLimits::BROWSER_DEFAULT
};

pub(super) fn check_dimensions(width: f64, height: f64, scale: f64) -> Result<(), ExternalError> {
    let w = (width * scale).ceil();
    let h = (height * scale).ceil();
    if !(1.0..=f64::from(SIDE)).contains(&w)
        || !(1.0..=f64::from(SIDE)).contains(&h)
        || !(1.0..=f64::from(SIDE)).contains(&width)
        || !(1.0..=f64::from(SIDE)).contains(&height)
        || w * h > LIMITS.max_pixels as f64
    {
        return Err(ExternalError::SnapshotDimensions);
    }
    Ok(())
}

pub(super) async fn capture(
    page: &mut CdpTargetSession<'_>,
    request: &ExternalRenderRequest,
    full_page: bool,
) -> Result<Vec<u8>, ExternalError> {
    let data = if full_page {
        let metrics = page.send("Page.getLayoutMetrics", json!({})).await?;
        let size = &metrics.result["cssContentSize"];
        let width = size["width"]
            .as_f64()
            .ok_or(CdpError::InvalidResponse("document width"))?
            .ceil();
        let height = size["height"]
            .as_f64()
            .ok_or(CdpError::InvalidResponse("document height"))?
            .ceil();
        check_dimensions(width, height, request.viewport.device_scale)?;
        let mut result = page
            .send(
                "Page.captureScreenshot",
                json!({
                    "format":"png","fromSurface":true,"captureBeyondViewport":true,
                    "clip":{"x":0,"y":0,"width":width,"height":height,"scale":1}
                }),
            )
            .await?
            .result;
        let serde_json::Value::String(data) = result["data"].take() else {
            return Err(ExternalError::MissingPng);
        };
        data
    } else {
        page.capture_screenshot().await?.data
    };
    let maximum = request.limits.max_bytes;
    // A base64 quartet has up to two bytes of padding. A file that lands
    // exactly on the requested byte limit must be accepted.
    if data.len().div_ceil(4).saturating_mul(3) > maximum.saturating_add(2) {
        return Err(ExternalError::SnapshotQuota { maximum });
    }
    let cancel = Cancellation::new();
    let clock = SystemClock::default();
    let control = TerminalTransactionControl::new(&cancel, &clock, None);
    let bytes = validated_external_png(&data, LIMITS, &control)?;
    if bytes.len() > maximum {
        return Err(ExternalError::SnapshotQuota { maximum });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_and_full_document_are_bounded_before_capture() {
        assert!(check_dimensions(1024., 16384., 1.).is_ok());
        assert!(check_dimensions(1280., 800., 2.).is_ok());
        for (width, height, scale) in [
            (1025., 16384., 1.),
            (2048., 2049., 2.),
            (1., 16385., 1.),
            (64., 1., f64::NAN),
            (0., 480., 1.),
            (800., 600., f64::INFINITY),
        ] {
            assert!(check_dimensions(width, height, scale).is_err());
        }
    }
}
