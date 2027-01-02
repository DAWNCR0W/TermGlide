//! Noninteractive Chrome/Chromium rendering boundary for the TermGlide application.
//!
//! This module owns app-level policy translation and lifecycle cleanup only. Chrome process
//! isolation remains in `tg-browser`, CDP transport remains in `tg-network`, and screenshot
//! projection remains in `tg-terminal`.

use std::fmt;
use std::path::PathBuf;

use serde::Serialize;
use tg_browser::{
    ExternalEngineError, ExternalEngineImagePolicy, ExternalEngineJavaScriptPolicy,
    ExternalEngineLaunchOptions, ExternalEngineProcess, ExternalEngineProxy,
    ExternalEngineProxyBypass, ExternalEngineViewport, discover_external_engine,
    launch_external_engine,
};
use tg_core::{Cancellation, SystemClock};
use tg_network::{
    CdpAccessibilityTree, CdpBrowserVersion, CdpError, CdpLimits, CdpSession, CdpTargetSession,
};
use tg_terminal::{
    Backend, ExternalFrameDecodeLimits, ExternalFrameError, ExternalFrameOptions,
    ExternalFrameSequence, ExternalFrameSequenceLimits, ProjectionLimits, Surface,
    TerminalCapabilities, TerminalTransactionControl,
};
use thiserror::Error;
use url::Url;

use crate::graphics::{self, GraphicsProtocol, PixelSize};
mod document;
mod snapshot;
pub use crate::links::Link as ExternalLink;
pub use document::{PageMetadata, SelectorWait};

/// Caller-selected policy inputs for one isolated external-engine launch.
#[derive(Debug, Clone, Default)]
pub struct ExternalEnginePolicies {
    pub executable_override: Option<PathBuf>,
    pub proxy: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub user_agent: Option<String>,
    pub disable_images: bool,
    pub disable_javascript: bool,
}

/// Browser viewport and device scale used for the external renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExternalViewport {
    pub width: u32,
    pub height: u32,
    pub device_scale: f64,
}

/// Bounded output limits owned by the application boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalRenderLimits {
    pub max_bytes: usize,
    pub max_cells: usize,
}

/// Inputs for one noninteractive external-engine rendering pass.
#[derive(Clone)]
pub struct ExternalRenderRequest {
    /// Serialized, already-classified browser target selected by the CLI layer.
    pub target: String,
    pub policies: ExternalEnginePolicies,
    pub viewport: ExternalViewport,
    pub terminal_columns: u16,
    pub terminal_rows: u16,
    pub backend: Backend,
    pub capabilities: TerminalCapabilities,
    pub limits: ExternalRenderLimits,
}

/// Selected Browser.getVersion fields retained for inspect output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExternalBrowserMetadata {
    pub protocol_version: String,
    pub product: String,
    pub revision: String,
    pub user_agent: String,
    pub javascript_version: String,
}

/// A fully rendered external page that is safe for a later output write.
#[derive(Debug, Clone)]
pub struct ExternalRenderedPage {
    pub target: String,
    pub browser: ExternalBrowserMetadata,
    pub cells: Option<Surface>,
    pub ansi: Option<Vec<u8>>,
    pub png: Option<Vec<u8>>,
    pub outer_html: Option<String>,
    pub text: Option<String>,
    pub page: Option<PageMetadata>,
    pub links: Option<Vec<ExternalLink>>,
    pub accessibility: Option<CdpAccessibilityTree>,
}

/// The output shape requested after a successful external render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalOutputKind {
    Inspect,
    SnapshotCells,
    SnapshotAnsi,
    SnapshotPng { full_page: bool },
    Graphics(GraphicsProtocol),
    DumpCells,
    DumpDom,
    DumpText,
    DumpMarkdown,
    DumpLinks,
    DumpAccessibility,
    RenderOnce,
}

impl fmt::Display for ExternalOutputKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Inspect => "inspect metadata",
            Self::SnapshotCells => "cell snapshot",
            Self::SnapshotAnsi => "ANSI snapshot",
            Self::SnapshotPng { .. } => "PNG snapshot",
            Self::Graphics(_) => "terminal graphics",
            Self::DumpCells => "cell dump",
            Self::DumpDom => "DOM dump",
            Self::DumpText => "visible text dump",
            Self::DumpMarkdown => "Markdown dump",
            Self::DumpLinks => "web links",
            Self::DumpAccessibility => "accessibility tree dump",
            Self::RenderOnce => "one-shot render",
        })
    }
}

/// Errors at the application-owned external-engine boundary.
#[derive(Debug, Error)]
pub enum ExternalError {
    #[error("browser operation cancelled")]
    Cancelled,
    #[error("external Chrome output does not support {output}")]
    UnsupportedOutput { output: ExternalOutputKind },
    #[error("proxy bypass entries require an explicit proxy endpoint")]
    ProxyBypassWithoutProxy,
    #[error("external Chrome target URLs with embedded credentials are not allowed")]
    TargetCredentialsDisallowed,
    #[error("external Chrome device scale must be finite and positive")]
    InvalidDeviceScale,
    #[error("external Chrome requires non-zero terminal geometry")]
    InvalidTerminalGeometry,
    #[error("external Chrome render limits must be non-zero")]
    InvalidRenderLimits,
    #[error("expected a valid nonempty CSS selector of at most 2048 bytes")]
    InvalidSelector,
    #[error("selector timeout must be between 1 and 120000 milliseconds")]
    InvalidWaitTimeout,
    #[error("no visible element matched the selector within {millis} ms")]
    SelectorTimeout { millis: u128 },
    #[error("external Chrome screenshot did not produce a terminal cell surface")]
    MissingCellSurface,
    #[error("external Chrome screenshot did not produce ANSI output")]
    MissingAnsiOutput,
    #[error("browser did not return a PNG")]
    MissingPng,
    #[error("PNG snapshot exceeds the 16384-pixel side or 16777216-pixel area limit")]
    SnapshotDimensions,
    #[error("PNG snapshot exceeds the output limit of {maximum} bytes")]
    SnapshotQuota { maximum: usize },
    #[error("external Chrome frame generation counter was exhausted")]
    FrameGenerationExhausted,
    #[error("external Chrome DOM dump did not produce outer HTML")]
    MissingOuterHtml,
    #[error("external Chrome DOM output used {actual} bytes, exceeding its quota of {maximum}")]
    DomOutputLimit { actual: usize, maximum: usize },
    #[error("visible page text exceeds the output limit of {maximum} bytes")]
    TextOutputLimit { maximum: usize },
    #[error("Markdown exceeds the document complexity or output limit ({maximum} bytes)")]
    MarkdownLimit { maximum: usize },
    #[error("could not read the visible page text")]
    MissingText,
    #[error("external Chrome accessibility tree was not captured for this output")]
    MissingAccessibilityTree,
    #[error("external engine target or proxy URL is invalid: {0}")]
    Url(#[from] url::ParseError),
    #[error("external engine lifecycle failed: {0}")]
    Engine(#[from] ExternalEngineError),
    #[error("external engine CDP operation failed: {0}")]
    Cdp(#[from] CdpError),
    #[error("external screenshot projection failed: {0}")]
    Frame(#[from] ExternalFrameError),
    #[error("external engine blocking task failed: {0}")]
    BlockingTask(String),
    #[error("external browser navigation failed: {message}")]
    NavigationFailed { message: String },
    #[error("external engine operation failed: {operation}; cleanup also failed: {cleanup}")]
    OperationAndCleanup {
        operation: Box<Self>,
        cleanup: Box<ExternalCleanupError>,
    },
    #[error("external engine cleanup failed: {0}")]
    Cleanup(#[source] ExternalCleanupError),
}

/// Result of probing one isolated local Chrome process for doctor-style diagnostics.
///
/// Discovery failures are returned as [`ExternalError`] because no executable path exists to
/// report. Once an executable is selected, startup and CDP failures stay in the diagnostic so a
/// caller can show both the selected path and a recovery error.
#[derive(Debug)]
pub enum ExternalEngineDiagnostic {
    Ready {
        executable: PathBuf,
        browser: ExternalBrowserMetadata,
    },
    Unhealthy {
        executable: PathBuf,
        error: ExternalError,
    },
}

/// Executes one noninteractive Chrome rendering pass without writing terminal output.
///
/// The caller receives a page only after the CDP connection has been closed and Chrome has been
/// shut down, including removal of its isolated temporary profile. This makes output publication
/// an explicit later step rather than a side effect of an incomplete browser operation.
pub async fn render(request: ExternalRenderRequest) -> Result<ExternalRenderedPage, ExternalError> {
    render_for_output(request, ExternalOutputKind::RenderOnce).await
}

/// Executes one noninteractive Chrome rendering pass for the requested output shape.
///
/// DOM, visible text and accessibility output skip screenshot projection.
pub async fn render_for_output(
    request: ExternalRenderRequest,
    output: ExternalOutputKind,
) -> Result<ExternalRenderedPage, ExternalError> {
    render_when_ready(request, output, None, &Cancellation::new()).await
}

/// Optionally wait for a visible element after the page's initial load.
pub async fn render_when_ready(
    request: ExternalRenderRequest,
    output: ExternalOutputKind,
    wait: Option<&SelectorWait>,
    cancel: &Cancellation,
) -> Result<ExternalRenderedPage, ExternalError> {
    if let Some(wait) = wait {
        wait.validate()?;
    }
    if matches!(output, ExternalOutputKind::SnapshotPng { .. }) {
        snapshot::check_dimensions(
            f64::from(request.viewport.width),
            f64::from(request.viewport.height),
            request.viewport.device_scale,
        )?;
    }
    let options = launch_options_for(&request)?;
    let process = launch_process(options, cancel).await?;
    let endpoint = process.endpoint().websocket_url();

    let CdpRenderOutcome {
        operation,
        close_error,
    } = render_via_cdp(&endpoint, &request, output, wait, cancel).await;
    let browser_shutdown = shutdown_process(process).await.err();
    finish_with_cleanup(operation, cleanup_error(close_error, browser_shutdown))
}

/// Runs only cross-platform executable discovery on a blocking worker.
///
/// This supports automatic interactive routing without accidentally launching an unsupported
/// interactive Chrome session.
pub async fn discover(executable_override: Option<PathBuf>) -> Result<PathBuf, ExternalError> {
    tokio::task::spawn_blocking(move || discover_external_engine(executable_override.as_deref()))
        .await
        .map_err(|source| ExternalError::BlockingTask(source.to_string()))?
        .map_err(ExternalError::from)
}

/// Discovers an executable, starts one isolated `about:blank` process, and reads
/// `Browser.getVersion` without navigating to a caller target.
///
/// The process and its temporary profile are shut down before this function resolves. A selected
/// executable that cannot launch or answer CDP is returned as [`ExternalEngineDiagnostic::Unhealthy`]
/// so doctor output can retain the path that needs recovery.
pub async fn diagnose(
    executable_override: Option<PathBuf>,
) -> Result<ExternalEngineDiagnostic, ExternalError> {
    diagnose_controlled(executable_override, &Cancellation::new()).await
}

/// Run the same isolated diagnostic but let the caller stop a pending launch.
pub async fn diagnose_controlled(
    executable_override: Option<PathBuf>,
    cancel: &Cancellation,
) -> Result<ExternalEngineDiagnostic, ExternalError> {
    let executable = discover(executable_override).await?;
    let mut options = ExternalEngineLaunchOptions::new(Url::parse("about:blank")?);
    options.executable_override = Some(executable.clone());

    let process = match launch_process(options, cancel).await {
        Ok(process) => process,
        Err(error) => {
            return Ok(ExternalEngineDiagnostic::Unhealthy { executable, error });
        }
    };
    let executable = process.executable_path().to_path_buf();
    let endpoint = process.endpoint().websocket_url();
    let (operation, close_error) = tokio::select! {
        _=cancel.cancelled()=>(Err(ExternalError::Cancelled),None),
        result=diagnose_via_cdp(&endpoint)=>result,
    };
    let browser_shutdown = shutdown_process(process).await.err();
    match finish_with_cleanup(operation, cleanup_error(close_error, browser_shutdown)) {
        Ok(browser) => Ok(ExternalEngineDiagnostic::Ready {
            executable,
            browser,
        }),
        Err(error) => Ok(ExternalEngineDiagnostic::Unhealthy { executable, error }),
    }
}

impl ExternalRenderedPage {
    /// Produces the stable plain-text cell representation used by `dump --format cells`.
    pub fn cell_text(&self) -> Result<String, ExternalError> {
        self.cells
            .as_ref()
            .map(surface_text)
            .ok_or(ExternalError::MissingCellSurface)
    }

    /// Returns screenshot ANSI output for a screenshot-rendered page.
    pub fn ansi(&self) -> Result<&[u8], ExternalError> {
        self.ansi.as_deref().ok_or(ExternalError::MissingAnsiOutput)
    }

    /// Returns serialized page HTML for a DOM-rendered page.
    pub fn outer_html(&self) -> Result<&str, ExternalError> {
        self.outer_html
            .as_deref()
            .ok_or(ExternalError::MissingOuterHtml)
    }
}

/// Builds the isolated `about:blank` launch policy for an app-selected target.
///
/// An interactive follow-up may reuse this policy translation without accepting raw Chromium
/// arguments or independently parsing proxy/user-agent settings.
pub(crate) fn launch_options_for(
    request: &ExternalRenderRequest,
) -> Result<ExternalEngineLaunchOptions, ExternalError> {
    launch_options(request)
}

/// Launches a previously validated isolated engine policy on Tokio's blocking worker pool.
async fn launch_process(
    options: ExternalEngineLaunchOptions,
    cancel: &Cancellation,
) -> Result<ExternalEngineProcess, ExternalError> {
    let cancellation = cancel.clone();
    tokio::task::spawn_blocking(move || launch_external_engine(&options, &cancellation))
        .await
        .map_err(|source| ExternalError::BlockingTask(source.to_string()))?
        .map_err(ExternalError::from)
}

/// Shuts down an app-owned external process and removes its temporary profile on a blocking worker.
pub(crate) async fn shutdown_process(
    mut process: ExternalEngineProcess,
) -> Result<(), BrowserShutdownFailure> {
    tokio::task::spawn_blocking(move || process.shutdown())
        .await
        .map_err(|source| BrowserShutdownFailure::Task(source.to_string()))?
        .map_err(BrowserShutdownFailure::Engine)
}

async fn render_via_cdp(
    endpoint: &str,
    request: &ExternalRenderRequest,
    output: ExternalOutputKind,
    wait: Option<&SelectorWait>,
    cancel: &Cancellation,
) -> CdpRenderOutcome {
    let connection = tokio::select! {
        _=cancel.cancelled()=>return CdpRenderOutcome{operation:Err(ExternalError::Cancelled),close_error:None},
        result=CdpSession::connect(endpoint,CdpLimits::default())=>result,
    };
    let mut session = match connection {
        Ok(session) => session,
        Err(error) => {
            return CdpRenderOutcome {
                operation: Err(error.into()),
                close_error: None,
            };
        }
    };

    let operation = tokio::select! {
        _=cancel.cancelled()=>Err(ExternalError::Cancelled),
        result=render_connected_session(&mut session, request, output, wait)=>result,
    };
    let close_error = session.close().await.err();
    CdpRenderOutcome {
        operation,
        close_error,
    }
}

async fn diagnose_via_cdp(
    endpoint: &str,
) -> (
    Result<ExternalBrowserMetadata, ExternalError>,
    Option<CdpError>,
) {
    let mut session = match CdpSession::connect(endpoint, CdpLimits::default()).await {
        Ok(session) => session,
        Err(error) => return (Err(error.into()), None),
    };
    let operation = session
        .browser_version()
        .await
        .map(browser_metadata)
        .map_err(ExternalError::from);
    let close_error = session.close().await.err();
    (operation, close_error)
}

async fn render_connected_session(
    session: &mut CdpSession,
    request: &ExternalRenderRequest,
    output: ExternalOutputKind,
    wait: Option<&SelectorWait>,
) -> Result<ExternalRenderedPage, ExternalError> {
    session.set_auto_dismiss_dialogs(true);
    let browser = browser_metadata(session.browser_version().await?);
    let mut page = {
        let mut page = session.attach_first_page().await?;
        page.page_enable().await?;
        page.set_device_metrics(
            request.viewport.width,
            request.viewport.height,
            request.viewport.device_scale,
        )
        .await?;
        if matches!(output, ExternalOutputKind::SnapshotPng { .. }) {
            // Classic scrollbars take layout space and become part of the
            // page image on Linux. Set this before navigation so responsive
            // content and cssContentSize see the requested viewport width.
            page.send(
                "Emulation.setScrollbarsHidden",
                serde_json::json!({"hidden":true}),
            )
            .await?;
        }
        let navigation = page.navigate(&request.target).await?;
        if let Some(message) = navigation.error_text.filter(|message| !message.is_empty()) {
            return Err(ExternalError::NavigationFailed { message });
        }
        page.wait_for_load().await?;
        if let Some(wait) = wait {
            wait.wait(&mut page).await?;
        }
        page
    };

    let scope = wait.and_then(|options| options.scope.as_deref());
    let mut rendered = ExternalRenderedPage {
        target: request.target.clone(),
        browser,
        cells: None,
        ansi: None,
        png: None,
        outer_html: None,
        text: None,
        page: None,
        links: None,
        accessibility: None,
    };
    match output {
        ExternalOutputKind::SnapshotPng { full_page } => {
            rendered.png = Some(snapshot::capture(&mut page, request, full_page).await?);
        }
        ExternalOutputKind::Inspect => {
            rendered.page = Some(document::inspect(&mut page).await?);
        }
        ExternalOutputKind::DumpLinks => {
            rendered.links = Some(crate::links::Links::extract(&mut page, scope).await?);
        }
        ExternalOutputKind::DumpMarkdown => {
            rendered.text =
                Some(document::markdown(&mut page, scope, request.limits.max_bytes).await?);
        }
        ExternalOutputKind::DumpDom => {
            let outer_html = if let Some(selector) = scope {
                document::fragment(&mut page, selector, request.limits.max_bytes, true).await?
            } else {
                let root_node_id = page.dom_get_document().await?;
                page.dom_get_outer_html(root_node_id).await?
            };
            validate_dom_output(request, &outer_html)?;
            rendered.outer_html = Some(outer_html);
        }
        ExternalOutputKind::DumpText => {
            rendered.text = Some(if let Some(selector) = scope {
                document::fragment(&mut page, selector, request.limits.max_bytes, false).await?
            } else {
                visible_text(&mut page, request.limits.max_bytes, false)
                    .await?
                    .text
            });
        }
        ExternalOutputKind::DumpAccessibility => {
            page.accessibility_enable().await?;
            rendered.accessibility = Some(page.accessibility_tree().await?);
        }
        ExternalOutputKind::Graphics(protocol) => {
            let screenshot = page.capture_screenshot().await?;
            let viewport = request.viewport;
            let pixels = PixelSize {
                width: (f64::from(viewport.width) * viewport.device_scale).round() as u32,
                height: (f64::from(viewport.height) * viewport.device_scale).round() as u32,
            };
            rendered.ansi = Some(graphics::encode(
                protocol,
                &screenshot.data,
                std::process::id(),
                request.terminal_columns,
                request.terminal_rows,
                pixels,
                request.limits.max_bytes,
            )?);
        }
        ExternalOutputKind::SnapshotCells
        | ExternalOutputKind::SnapshotAnsi
        | ExternalOutputKind::DumpCells
        | ExternalOutputKind::RenderOnce => {
            let screenshot = page.capture_screenshot().await?;
            let (cells, ansi) = project_screenshot(request, &screenshot.data)?;
            rendered.cells = Some(cells);
            rendered.ansi = Some(ansi);
        }
    }
    Ok(rendered)
}

pub(crate) struct VisibleText {
    pub text: String,
    pub article_start: Option<String>,
    pub headings: Vec<crate::reader::HeadingSpan>,
}

/// Read rendered text without sending an unbounded string over CDP. The reader
/// can show a marked prefix, while a dump must fit the entire UTF-8 output.
pub(crate) async fn visible_text(
    target: &mut CdpTargetSession<'_>,
    max_bytes: usize,
    reader: bool,
) -> Result<VisibleText, ExternalError> {
    // UTF-16 code units never outnumber UTF-8 bytes. Limit the transfer first,
    // then enforce the actual byte budget on the decoded, terminal-safe text.
    let limit = max_bytes.min(CdpLimits::default().max_message_bytes);
    let outline = include_str!("reader/headings.js");
    let expression = format!(
        r#"(() => {{
            const text = document.body?.innerText ?? '';
            let end = Math.min(text.length, {limit});
            const last = text.charCodeAt(end - 1);
            if (end < text.length && last >= 0xd800 && last <= 0xdbff) end--;
            // A single rendered article is a useful entry point on long pages.
            // Keep the full document so Home, search and scrolling still reach the navigation.
            let article = '';
            const headings = [];
            if ({reader}) {{
                const articles = document.getElementsByTagName('article');
                if (articles.length === 1 && articles[0].getClientRects().length) {{
                    const body = articles[0].innerText.trim();
                    if (body.length >= 160) article = body.slice(0, 96).toWellFormed();
                }}
                headings.push(...{outline}(text.slice(0,end)));
            }}
            return {{text: text.slice(0, end).toWellFormed(), truncated: end < text.length, article, headings}};
        }})()"#
    );
    let evaluation = crate::isolated::evaluate(target, &expression, true).await?;
    let value = &evaluation["value"];
    let text = value["text"].as_str().ok_or(ExternalError::MissingText)?;
    let clipped = value["truncated"]
        .as_bool()
        .ok_or(ExternalError::MissingText)?;
    let text = bounded_text(text, clipped, max_bytes, reader)?;
    let article_start = value["article"]
        .as_str()
        .filter(|anchor| reader && !anchor.is_empty() && anchor.len() <= 384)
        .map(str::to_owned);
    let headings = value["headings"]
        .as_array()
        .filter(|_| reader)
        .into_iter()
        .flatten()
        .take(200)
        .filter_map(|entry| {
            let level = entry[0].as_u64().filter(|n| (1..=6).contains(n))?;
            let start = usize::try_from(entry[1].as_u64()?).ok()?;
            let end = usize::try_from(entry[2].as_u64()?).ok()?;
            (start < end && end <= limit && end - start <= 256).then_some(
                crate::reader::HeadingSpan {
                    level: level as u8,
                    start,
                    end,
                },
            )
        })
        .collect();
    Ok(VisibleText {
        text,
        article_start,
        headings,
    })
}

fn bounded_text(
    text: &str,
    clipped: bool,
    max_bytes: usize,
    truncate: bool,
) -> Result<String, ExternalError> {
    const MARKER: &str = "\n[… truncated]";
    let mut safe: String = text
        .chars()
        .map(|ch| match ch {
            '\n' | '\t' => ch,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .collect();
    if clipped || safe.len() > max_bytes {
        if !truncate || max_bytes < MARKER.len() {
            return Err(ExternalError::TextOutputLimit { maximum: max_bytes });
        }
        safe.truncate(safe.floor_char_boundary(max_bytes - MARKER.len()));
        safe.push_str(MARKER);
    }
    Ok(safe)
}

/// Tiny native Chrome windows can stall screenshots for seconds after a
/// compositor pause. Set the actual page size separately via CDP before
/// navigation, preserving the requested CSS viewport and device scale.
pub(crate) fn browser_window(
    viewport: ExternalEngineViewport,
) -> Result<ExternalEngineViewport, ExternalEngineError> {
    ExternalEngineViewport::new(viewport.width().max(320), viewport.height().max(240))
}

fn launch_options(
    request: &ExternalRenderRequest,
) -> Result<ExternalEngineLaunchOptions, ExternalError> {
    validate_request(request)?;
    let target = Url::parse(&request.target)?;
    if !target.username().is_empty() || target.password().is_some() {
        return Err(ExternalError::TargetCredentialsDisallowed);
    }

    let mut options = ExternalEngineLaunchOptions::new(Url::parse("about:blank")?);
    options.executable_override = request.policies.executable_override.clone();
    let viewport = ExternalEngineViewport::new(request.viewport.width, request.viewport.height)?;
    options.viewport = Some(browser_window(viewport)?);
    options.user_agent = request.policies.user_agent.clone();
    options.proxy = external_proxy(&request.policies)?;
    options.javascript = if request.policies.disable_javascript {
        ExternalEngineJavaScriptPolicy::Disabled
    } else {
        ExternalEngineJavaScriptPolicy::Enabled
    };
    options.images = if request.policies.disable_images {
        ExternalEngineImagePolicy::Disabled
    } else {
        ExternalEngineImagePolicy::Enabled
    };
    Ok(options)
}

fn validate_request(request: &ExternalRenderRequest) -> Result<(), ExternalError> {
    if request.terminal_columns == 0 || request.terminal_rows == 0 {
        return Err(ExternalError::InvalidTerminalGeometry);
    }
    if request.limits.max_bytes == 0 || request.limits.max_cells == 0 {
        return Err(ExternalError::InvalidRenderLimits);
    }
    if !request.viewport.device_scale.is_finite() || request.viewport.device_scale <= 0.0 {
        return Err(ExternalError::InvalidDeviceScale);
    }
    Ok(())
}

fn validate_dom_output(
    request: &ExternalRenderRequest,
    outer_html: &str,
) -> Result<(), ExternalError> {
    if outer_html.len() > request.limits.max_bytes {
        return Err(ExternalError::DomOutputLimit {
            actual: outer_html.len(),
            maximum: request.limits.max_bytes,
        });
    }
    Ok(())
}

fn external_proxy(
    policies: &ExternalEnginePolicies,
) -> Result<Option<ExternalEngineProxy>, ExternalError> {
    let proxy = policies
        .proxy
        .as_deref()
        .filter(|proxy| !proxy.trim().is_empty());
    let Some(proxy) = proxy else {
        return if policies.proxy_bypass.is_empty() {
            Ok(None)
        } else {
            Err(ExternalError::ProxyBypassWithoutProxy)
        };
    };

    let proxy = ExternalEngineProxy::new(Url::parse(proxy)?)?;
    if policies.proxy_bypass.is_empty() {
        return Ok(Some(proxy));
    }
    let bypass = ExternalEngineProxyBypass::new(
        policies
            .proxy_bypass
            .iter()
            .flat_map(|entries| entries.split(',')),
    )?;
    Ok(Some(proxy.with_bypass(bypass)))
}

fn browser_metadata(version: CdpBrowserVersion) -> ExternalBrowserMetadata {
    ExternalBrowserMetadata {
        protocol_version: version.protocol_version,
        product: version.product,
        revision: version.revision,
        user_agent: version.user_agent,
        javascript_version: version.js_version,
    }
}

fn project_screenshot(
    request: &ExternalRenderRequest,
    screenshot: &str,
) -> Result<(Surface, Vec<u8>), ExternalError> {
    ExternalFrameProjector::new(request)?.project(screenshot)
}

/// Retains an `ExternalFrameSequence` for one caller-owned external screenshot stream.
///
/// The type stays crate-private so a future interactive adapter can reuse the exact decode,
/// projection, and ANSI bounds without widening the external process boundary.
pub(crate) struct ExternalFrameProjector {
    backend: Backend,
    capabilities: TerminalCapabilities,
    columns: u16,
    rows: u16,
    decode_limits: ExternalFrameDecodeLimits,
    projection_limits: ProjectionLimits,
    sequence_limits: ExternalFrameSequenceLimits,
    sequence: ExternalFrameSequence,
}

impl ExternalFrameProjector {
    pub(crate) fn new(request: &ExternalRenderRequest) -> Result<Self, ExternalError> {
        validate_request(request)?;
        Ok(Self {
            backend: cell_projection_backend(request.backend),
            capabilities: request.capabilities,
            columns: request.terminal_columns,
            rows: request.terminal_rows,
            decode_limits: decode_limits(request.limits),
            projection_limits: projection_limits(request.limits),
            sequence_limits: sequence_limits(request.limits),
            sequence: ExternalFrameSequence::new(),
        })
    }

    /// Converts the next CDP screenshot into a bounded cell surface and ANSI diff.
    pub(crate) fn project(
        &mut self,
        screenshot: &str,
    ) -> Result<(Surface, Vec<u8>), ExternalError> {
        let cancellation = Cancellation::new();
        let clock = SystemClock::default();
        let control = TerminalTransactionControl::new(&cancellation, &clock, None);
        let generation = self
            .sequence
            .latest_generation()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(ExternalError::FrameGenerationExhausted)?;
        let output = self.sequence.push_png_base64_for_generation_controlled(
            generation,
            screenshot,
            &self.capabilities,
            ExternalFrameOptions::new(
                self.backend,
                self.columns,
                self.rows,
                self.decode_limits,
                self.projection_limits,
                self.sequence_limits,
            ),
            &control,
        )?;
        let cells = self
            .sequence
            .previous()
            .cloned()
            .ok_or(ExternalError::MissingCellSurface)?;
        let (_, ansi) = output.into_parts();
        Ok((cells, ansi))
    }
}

const fn cell_projection_backend(backend: Backend) -> Backend {
    match backend {
        Backend::Cells | Backend::Halfblock | Backend::Quadrant | Backend::Braille => backend,
        Backend::Auto | Backend::Text => Backend::Cells,
    }
}

fn decode_limits(limits: ExternalRenderLimits) -> ExternalFrameDecodeLimits {
    let defaults = ExternalFrameDecodeLimits::BROWSER_DEFAULT;
    ExternalFrameDecodeLimits {
        max_base64_bytes: defaults
            .max_base64_bytes
            .min(limits.max_bytes.saturating_mul(2)),
        max_png_bytes: defaults.max_png_bytes.min(limits.max_bytes),
        max_width: defaults.max_width,
        max_height: defaults.max_height,
        max_pixels: defaults.max_pixels,
        max_decoded_bytes: defaults.max_decoded_bytes.min(limits.max_bytes),
    }
}

fn projection_limits(limits: ExternalRenderLimits) -> ProjectionLimits {
    ProjectionLimits {
        max_cells: limits.max_cells,
        max_pixels: ExternalFrameDecodeLimits::BROWSER_DEFAULT.max_pixels,
        max_output_bytes: limits.max_bytes,
    }
}

fn sequence_limits(limits: ExternalRenderLimits) -> ExternalFrameSequenceLimits {
    ExternalFrameSequenceLimits {
        max_operations: ExternalFrameSequenceLimits::BROWSER_DEFAULT.max_operations,
        max_output_bytes: limits.max_bytes,
    }
}

fn surface_text(surface: &Surface) -> String {
    let mut output = String::new();
    for row in 0..surface.rows() {
        let mut line = String::new();
        for column in 0..surface.columns() {
            if let Some(cell) = surface.get(column, row) {
                line.push_str(&cell.grapheme);
            }
        }
        output.push_str(line.trim_end());
        output.push('\n');
    }
    output
}

fn finish_with_cleanup<T>(
    operation: Result<T, ExternalError>,
    cleanup: Option<ExternalCleanupError>,
) -> Result<T, ExternalError> {
    match (operation, cleanup) {
        (Ok(value), None) => Ok(value),
        (Ok(_), Some(cleanup)) => Err(ExternalError::Cleanup(cleanup)),
        (Err(operation), None) => Err(operation),
        (Err(operation), Some(cleanup)) => Err(ExternalError::OperationAndCleanup {
            operation: Box::new(operation),
            cleanup: Box::new(cleanup),
        }),
    }
}

fn cleanup_error(
    cdp: Option<CdpError>,
    browser: Option<BrowserShutdownFailure>,
) -> Option<ExternalCleanupError> {
    match (cdp, browser) {
        (None, None) => None,
        (Some(cdp), None) => Some(ExternalCleanupError::CdpClose(cdp)),
        (None, Some(BrowserShutdownFailure::Engine(browser))) => {
            Some(ExternalCleanupError::BrowserShutdown(browser))
        }
        (None, Some(BrowserShutdownFailure::Task(task))) => {
            Some(ExternalCleanupError::BrowserShutdownTask(task))
        }
        (Some(cdp), Some(BrowserShutdownFailure::Engine(browser))) => {
            Some(ExternalCleanupError::CdpAndBrowserShutdown { cdp, browser })
        }
        (Some(cdp), Some(BrowserShutdownFailure::Task(task))) => {
            Some(ExternalCleanupError::CdpAndBrowserShutdownTask { cdp, task })
        }
    }
}

struct CdpRenderOutcome {
    operation: Result<ExternalRenderedPage, ExternalError>,
    close_error: Option<CdpError>,
}

#[derive(Debug)]
pub(crate) enum BrowserShutdownFailure {
    Engine(ExternalEngineError),
    Task(String),
}

/// Cleanup failures retained alongside the primary operation error when both occur.
#[derive(Debug, Error)]
pub enum ExternalCleanupError {
    #[error("failed to close the CDP session: {0}")]
    CdpClose(#[source] CdpError),
    #[error("failed to shut down the external browser: {0}")]
    BrowserShutdown(#[source] ExternalEngineError),
    #[error("external browser shutdown task failed: {0}")]
    BrowserShutdownTask(String),
    #[error(
        "failed to close the CDP session ({cdp}) and shut down the external browser ({browser})"
    )]
    CdpAndBrowserShutdown {
        #[source]
        cdp: CdpError,
        browser: ExternalEngineError,
    },
    #[error("failed to close the CDP session ({cdp}) and run browser shutdown ({task})")]
    CdpAndBrowserShutdownTask {
        #[source]
        cdp: CdpError,
        task: String,
    },
}

#[cfg(test)]
mod tests {
    use tg_terminal::Backend;

    use super::{ExternalError, bounded_text, cell_projection_backend};

    #[test]
    fn browser_window_has_a_floor_without_changing_the_page_viewport() -> Result<(), ExternalError>
    {
        let page = tg_browser::ExternalEngineViewport::new(230, 140)?;
        let window = super::browser_window(page)?;
        assert_eq!((window.width(), window.height()), (320, 240));
        assert_eq!((page.width(), page.height()), (230, 140));
        let wide = tg_browser::ExternalEngineViewport::new(1280, 720)?;
        assert_eq!(super::browser_window(wide)?, wide);
        Ok(())
    }

    #[test]
    fn visible_text_preserves_line_breaks_without_terminal_controls() -> Result<(), ExternalError> {
        let text = bounded_text("a\u{1b}[2J\u{9b}b\r\n\t한글", false, 32, false)?;
        assert_eq!(text, "a [2J b \n\t한글");
        Ok(())
    }

    #[test]
    fn reader_clips_at_utf8_boundaries_while_dump_rejects_partial_text() -> Result<(), ExternalError>
    {
        let limit = "한\n[… truncated]".len() + 1;
        let text = "한🦀abcdefghijklmnop";
        assert_eq!(bounded_text(text, false, limit, true)?, "한\n[… truncated]");
        assert!(matches!(
            bounded_text(text, false, limit, false),
            Err(ExternalError::TextOutputLimit { .. })
        ));
        assert!(matches!(
            bounded_text("short", true, limit, false),
            Err(ExternalError::TextOutputLimit { .. })
        ));
        Ok(())
    }

    #[test]
    fn screenshot_projection_stays_in_the_cell_and_ansi_boundary() {
        assert_eq!(cell_projection_backend(Backend::Cells), Backend::Cells);
        assert_eq!(
            cell_projection_backend(Backend::Halfblock),
            Backend::Halfblock
        );
        assert_eq!(cell_projection_backend(Backend::Braille), Backend::Braille);
        assert_eq!(
            cell_projection_backend(Backend::Quadrant),
            Backend::Quadrant
        );
        assert_eq!(cell_projection_backend(Backend::Text), Backend::Cells);
    }
}
