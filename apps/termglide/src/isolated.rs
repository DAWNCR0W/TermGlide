//! Evaluate application-owned helpers in a separate execution context. A site's
//! own JavaScript must not be able to replace the DOM methods used for hit tests.
use serde_json::{Value, json};
use tg_network::{CdpError, CdpTargetSession};

async fn context(page: &mut CdpTargetSession<'_>) -> Result<u64, CdpError> {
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
    world["executionContextId"]
        .as_u64()
        .ok_or(CdpError::InvalidResponse("execution context"))
}

/// Always send caller data as a CDP value, separate from the fixed helper.
pub(crate) async fn call(
    page: &mut CdpTargetSession<'_>,
    function: &str,
    argument: Value,
) -> Result<Value, CdpError> {
    let id = context(page).await?;
    let mut response = page
        .send(
            "Runtime.callFunctionOn",
            json!({
                "executionContextId":id, "functionDeclaration":function, "returnByValue":true,
                "arguments":[{"value":argument}], "silent":true
            }),
        )
        .await?
        .result;
    if response.get("exceptionDetails").is_some() {
        return Err(CdpError::InvalidResponse("isolated function"));
    }
    Ok(response["result"]["value"].take())
}

pub(crate) async fn evaluate(
    page: &mut CdpTargetSession<'_>,
    expression: &str,
    by_value: bool,
) -> Result<Value, CdpError> {
    let id = context(page).await?;
    evaluate_in(page, id, expression, by_value).await
}

// Reuse one read-only measurement context for successive compositor frames.
// Page navigation or changing the target invalidates it. No handles are cached.
#[derive(Default)]
pub(crate) struct MeasurementWorld {
    current: Option<(String, u64)>,
}

impl MeasurementWorld {
    pub(crate) fn reset(&mut self) {
        self.current = None;
    }

    pub(crate) async fn measure(
        &mut self,
        page: &mut CdpTargetSession<'_>,
        expression: &str,
    ) -> Result<Value, CdpError> {
        if let Some((session, id)) = &self.current
            && session == page.session_id()
        {
            match evaluate_in(page, *id, expression, true).await {
                Err(CdpError::Protocol(_)) => self.reset(),
                result => return result,
            }
        }
        let id = context(page).await?;
        let value = evaluate_in(page, id, expression, true).await?;
        self.current = Some((page.session_id().to_owned(), id));
        Ok(value)
    }
}

async fn evaluate_in(
    page: &mut CdpTargetSession<'_>,
    context: u64,
    expression: &str,
    by_value: bool,
) -> Result<Value, CdpError> {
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

pub(crate) const FIRST_VISIBLE: &str = r#"function (selector) {
    const nodes=document.querySelectorAll(selector);
    for (let i=0; i<nodes.length && i<4096; i++) {
        const element=nodes[i];
        if (!element.checkVisibility({checkOpacity:true,checkVisibilityCSS:true})) continue;
        const box=element.getBoundingClientRect();
        if (box.width>0 && box.height>0) return element;
    }
    return null;
}"#;

/// Use the same visibility check for readiness and extraction. If a dynamic
/// page removes the selected root, never broaden the dump to the entire page.
pub(crate) async fn scoped(
    page: &mut CdpTargetSession<'_>,
    selector: Option<&str>,
    function: &str,
    argument: Value,
) -> Result<Value, CdpError> {
    let script = format!(
        r#"function(args) {{
        const root=args.selector ? ({FIRST_VISIBLE})(args.selector) : document;
        return root ? ({function})(root,args.argument) : null;
    }}"#
    );
    let value = call(
        page,
        &script,
        json!({"selector":selector,"argument":argument}),
    )
    .await?;
    if value.is_null() {
        return Err(CdpError::InvalidResponse("selected element disappeared"));
    }
    Ok(value)
}
