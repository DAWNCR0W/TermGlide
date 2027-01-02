//! Opt-in readiness checks and lightweight metadata for scripted use. User
//! selectors are CDP values and never become part of a JavaScript expression.
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tg_network::{CdpError, CdpTargetSession};
use url::Url;

use super::ExternalError;

#[derive(Debug, Clone)]
pub struct SelectorWait {
    pub selector: String,
    /// Optional extraction root for structured dumps.
    pub scope: Option<String>,
    pub timeout: Duration,
}

impl SelectorWait {
    pub(super) fn validate(&self) -> Result<(), ExternalError> {
        for selector in std::iter::once(self.selector.as_str()).chain(self.scope.as_deref()) {
            if selector.trim().is_empty()
                || selector.len() > 2048
                || selector.chars().any(char::is_control)
            {
                return Err(ExternalError::InvalidSelector);
            }
        }
        if self.timeout < Duration::from_millis(1) || self.timeout > Duration::from_secs(120) {
            return Err(ExternalError::InvalidWaitTimeout);
        }
        Ok(())
    }

    pub(super) async fn wait(&self, page: &mut CdpTargetSession<'_>) -> Result<(), ExternalError> {
        let script = format!(
            r#"function(selectors) {{
            const first = {};
            try {{ return selectors.map(first).every(Boolean) ? 'ready' : 'pending'; }}
            catch {{ return 'invalid'; }}
        }}"#,
            crate::isolated::FIRST_VISIBLE
        );
        let selectors = if let Some(scope) = &self.scope
            && *scope != self.selector
        {
            json!([self.selector, scope])
        } else {
            json!([self.selector])
        };
        let deadline = tokio::time::timeout(self.timeout, async {
            let mut delay = Duration::from_millis(30);
            loop {
                let state = crate::isolated::call(page, &script, selectors.clone()).await;
                match state {
                    Ok(value) => match value.as_str() {
                        Some("ready") => return Ok(()),
                        Some("pending") => {}
                        Some("invalid") => return Err(ExternalError::InvalidSelector),
                        _ => return Err(CdpError::InvalidResponse("selector status").into()),
                    },
                    // A SPA may replace the document between frame discovery and
                    // execution. Only retry that transient loss of execution context.
                    Err(CdpError::Protocol(error))
                        if error.code == -32000
                            && (error.message.contains("context")
                                || error.message.contains("frame")) => {}
                    Err(error) => return Err(error.into()),
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_millis(160));
            }
        })
        .await;
        deadline.unwrap_or(Err(ExternalError::SelectorTimeout {
            millis: self.timeout.as_millis(),
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageMetadata {
    pub title: String,
    pub final_url: Option<String>,
    pub http_status: Option<u16>,
    pub content_type: String,
    pub language: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub device_scale: f64,
    pub document_width: u32,
    pub document_height: u32,
    pub link_count: u32,
}

const INSPECT: &str = r#"(() => {
    const root=document.scrollingElement || document.documentElement;
    const status=performance.getEntriesByType('navigation')[0]?.responseStatus;
    const url=location.href;
    return {
        title: document.title.slice(0,1024).toWellFormed(),
        final_url: url.length<=32768 && ['https:','http:'].includes(location.protocol) ? url : null,
        http_status: status>=100 && status<600 ? status : null,
        content_type: document.contentType.slice(0,128),
        language: (document.documentElement?.lang || '').slice(0,64).toWellFormed(),
        viewport_width: innerWidth, viewport_height: innerHeight, device_scale: devicePixelRatio,
        document_width: root?.scrollWidth || 0, document_height: root?.scrollHeight || 0,
        link_count: document.links.length
    };
})()"#;

pub(super) async fn inspect(
    page: &mut CdpTargetSession<'_>,
) -> Result<PageMetadata, ExternalError> {
    let mut result = crate::isolated::evaluate(page, INSPECT, true).await?;
    let mut info: PageMetadata = serde_json::from_value(result["value"].take())
        .map_err(|_| CdpError::InvalidResponse("page metadata"))?;
    if !info
        .final_url
        .as_deref()
        .and_then(|s| Url::parse(s).ok())
        .is_some_and(|url| {
            url.as_str().len() <= tg_url::MAX_ADDRESS_BYTES
                && matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        })
    {
        info.final_url = None;
    }
    for text in [&mut info.title, &mut info.language, &mut info.content_type] {
        text.retain(|c| !c.is_control() && !crate::address_bar::directional_control(c));
    }
    Ok(info)
}

pub(super) async fn fragment(
    page: &mut CdpTargetSession<'_>,
    selector: &str,
    maximum: usize,
    dom: bool,
) -> Result<String, ExternalError> {
    let script = r#"function(root, options) {
        const text=options.dom ? root.outerHTML : root.innerText || '';
        return text.length>options.limit ? {clipped:true} : {text:text.toWellFormed(),clipped:false};
    }"#;
    let result = crate::isolated::scoped(
        page,
        Some(selector),
        script,
        json!({"dom":dom,"limit":maximum}),
    )
    .await?;
    if result["clipped"] == true {
        return Err(ExternalError::TextOutputLimit { maximum });
    }
    let text = result["text"].as_str().ok_or(ExternalError::MissingText)?;
    if dom {
        Ok(text.to_owned())
    } else {
        super::bounded_text(text, false, maximum, false)
    }
}

pub(super) async fn markdown(
    page: &mut CdpTargetSession<'_>,
    scope: Option<&str>,
    maximum: usize,
) -> Result<String, ExternalError> {
    let maximum = maximum.min(1024 * 1024);
    let value =
        crate::isolated::scoped(page, scope, include_str!("markdown.js"), json!(maximum)).await?;
    if value["clipped"]
        .as_bool()
        .ok_or(ExternalError::MissingText)?
    {
        return Err(ExternalError::MarkdownLimit { maximum });
    }
    let text = value["text"].as_str().ok_or(ExternalError::MissingText)?;
    super::bounded_text(text, false, maximum, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_wait_policy_fails_before_browser_launch() {
        for invalid in ["", "    ", "\x1b[31m", &"é".repeat(1025)] {
            let wait = SelectorWait {
                selector: invalid.into(),
                scope: None,
                timeout: Duration::from_secs(1),
            };
            assert!(matches!(
                wait.validate(),
                Err(ExternalError::InvalidSelector)
            ));
        }
        let mut wait = SelectorWait {
            selector: "#ready".into(),
            scope: None,
            timeout: Duration::ZERO,
        };
        assert!(matches!(
            wait.validate(),
            Err(ExternalError::InvalidWaitTimeout)
        ));
        wait.timeout = Duration::from_secs(121);
        assert!(wait.validate().is_err());
        wait.timeout = Duration::from_secs(1);
        assert!(wait.validate().is_ok());
    }
}
