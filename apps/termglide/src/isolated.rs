//! Evaluate application-owned helpers in a separate execution context. A site's
//! own JavaScript must not be able to replace the DOM methods used for hit tests.
use serde_json::{Value, json};
use tg_network::{CdpError, CdpTargetSession};

pub(crate) async fn evaluate(
    page: &mut CdpTargetSession<'_>,
    expression: &str,
    by_value: bool,
) -> Result<Value, CdpError> {
    let tree = page.send("Page.getFrameTree", json!({})).await?.result;
    let frame = tree["frameTree"]["frame"]["id"]
        .as_str()
        .ok_or(CdpError::InvalidResponse("main frame"))?;
    let world = page
        .send(
            "Page.createIsolatedWorld",
            json!({
                "frameId":frame, "worldName":"TermGlide"
            }),
        )
        .await?
        .result;
    let context = world["executionContextId"]
        .as_u64()
        .ok_or(CdpError::InvalidResponse("execution context"))?;
    let mut result = page
        .send(
            "Runtime.evaluate",
            json!({
                "contextId":context, "expression":expression, "returnByValue":by_value,
                "silent":true, "timeout":1500
            }),
        )
        .await?
        .result;
    if result.get("exceptionDetails").is_some() {
        return Err(CdpError::InvalidResponse("isolated evaluation"));
    }
    Ok(result["result"].take())
}
