//! Interactive external-Chrome loop ownership for terminal hosts.
//!
//! The loop shares one isolated Chrome profile across its tabs, streams the active page,
//! projects bounded screenshots into incremental ANSI, and forwards only decoded terminal input.
//! It intentionally does not own CLI parsing, persistent profiles, credentials, or raw terminal
//! byte handling.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tg_browser::{
    ExternalEngineError, ExternalEngineImagePolicy, ExternalEngineJavaScriptPolicy,
    ExternalEngineLaunchOptions, ExternalEngineProcess, ExternalEngineProxy,
    ExternalEngineProxyBypass, ExternalEngineViewport, ExternalInputAdapter, ExternalInputError,
    ExternalInputGeometry, ShellInputEvent, launch_external_engine,
};
use tg_core::{Cancellation, SystemClock};
use tg_network::{CdpError, CdpLimits, CdpSession};
use tg_platform::{PlatformError, TerminalGuard, shutdown_signal};
use tg_terminal::{
    Backend, ExternalFrameDecodeLimits, ExternalFrameError, ExternalFrameOptions,
    ExternalFrameSequence, ExternalFrameSequenceLimits, ExternalFrameSequenceOutput, InputEvent,
    KeyEventKind, ProjectionLimits, Surface, TerminalBackendFeedback, TerminalCapabilities,
    TerminalTransactionControl,
};
use thiserror::Error;
use tokio::time::Instant;

mod controls;
mod find;
mod help;
mod hints;
mod live;
mod location;
mod start;
mod tab_ui;
mod tabs;
use crate::graphics::{GraphicsProtocol, PixelSize};
use crate::hybrid::TextLayer;
use controls::{Action, Controls, View, handle_input};
use tg_terminal::bands::{BandRenderer, Protocol};
use url::Url;

use crate::external::{ExternalEnginePolicies, ExternalRenderRequest};
use crate::interactive::{
    InteractiveError, InteractiveEvent, UnsupportedInputFeature, external_crossterm_events,
};

const ABOUT_BLANK: &str = "about:blank";

trait PageOverlay {
    fn cells(&self, surface: &mut Surface, mono: bool) -> Result<(), tg_terminal::SurfaceError>;
    fn pixels(&self, surface: &mut tg_terminal::RgbaSurface, columns: u16, rows: u16);
}

/// Preferences for a live terminal. The reusable host API uses the product defaults.
pub struct InteractiveOptions {
    pub search_template: String,
    pub reader: bool,
    pub graphics: Option<crate::graphics::GraphicsProtocol>,
    pub custom_viewport: bool,
    pub initial_tabs: Vec<String>,
    pub freeze_background: bool,
    /// Cap passive redraws. The default responds at full speed to input.
    pub max_fps: Option<u16>,
    pub language: crate::UiLanguage,
    pub hybrid: bool,
}

impl Default for InteractiveOptions {
    fn default() -> Self {
        Self {
            search_template: tg_config::BrowserConfig::default().default_search,
            reader: false,
            graphics: None,
            custom_viewport: false,
            initial_tabs: Vec::new(),
            freeze_background: false,
            max_fps: None,
            language: crate::UiLanguage::En,
            hybrid: false,
        }
    }
}

// The last line belongs to the browser, never to a link underneath it.
fn page_rows(rows: u16) -> u16 {
    rows.saturating_sub(1).max(1)
}

/// Bounded configuration for one interactive external-Chrome journey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalInteractiveLimits {
    /// Maximum decoded interactive events accepted before the runner exits with an error.
    pub max_events: usize,
    /// Bounded CDP transport limits for the loopback DevTools connection.
    pub cdp: CdpLimits,
    /// Bounds applied while decoding each Chrome screenshot.
    pub frame_decode: ExternalFrameDecodeLimits,
    /// Bounds applied while projecting each Chrome screenshot to terminal cells.
    pub projection: ProjectionLimits,
    /// Bounds applied while producing each incremental ANSI frame.
    pub sequence: ExternalFrameSequenceLimits,
    /// Interval used to notice a genuinely exited external browser process.
    pub crash_poll_interval: Duration,
    /// One real relaunch is supported after an observed external-browser exit.
    pub max_relaunches: usize,
}

impl Default for ExternalInteractiveLimits {
    fn default() -> Self {
        Self {
            max_events: 1_000_000,
            cdp: CdpLimits::default(),
            frame_decode: ExternalFrameDecodeLimits::BROWSER_DEFAULT,
            projection: ProjectionLimits::default(),
            sequence: ExternalFrameSequenceLimits::BROWSER_DEFAULT,
            crash_poll_interval: Duration::from_millis(250),
            max_relaunches: 1,
        }
    }
}

impl ExternalInteractiveLimits {
    fn validate(&self) -> Result<(), ExternalInteractiveError> {
        if self.max_events == 0 || self.crash_poll_interval.is_zero() || self.max_relaunches > 1 {
            return Err(ExternalInteractiveError::InvalidLimits);
        }
        validate_frame_limits(self.frame_decode, self.projection, self.sequence)
    }
}

/// Why an interactive external-Chrome runner stopped normally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalInteractiveExitReason {
    Quit,
    EndOfInput,
    Cancelled,
}

/// Bounded completion metadata for one interactive external-Chrome journey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalInteractiveReport {
    pub reason: ExternalInteractiveExitReason,
    pub events_processed: usize,
    pub frames_written: usize,
    pub relaunches: usize,
}

/// An interactive event that cannot authorize a CDP input operation in this loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalInteractiveUnsupportedEvent {
    InteractiveFeature(UnsupportedInputFeature),
    ImeComposition,
}

/// Cleanup failures retained when a primary external-interactive operation also fails.
#[derive(Debug, Error)]
pub enum ExternalInteractiveCleanupError {
    #[error("failed to close the CDP session: {0}")]
    CdpClose(#[source] CdpError),
    #[error("failed to shut down the external browser: {0}")]
    BrowserShutdown(#[source] ExternalEngineError),
    #[error("external browser shutdown task failed: {message}")]
    BrowserShutdownTask { message: String },
    #[error("external browser profile remained after shutdown: {profile_dir}")]
    ProfileNotRemoved { profile_dir: PathBuf },
    #[error("failed to close CDP ({cdp}) and clean up the browser ({browser})")]
    CdpAndBrowserShutdown {
        cdp: CdpError,
        browser: Box<ExternalInteractiveCleanupError>,
    },
}

/// Errors confined to the interactive external-Chrome boundary.
#[derive(Debug, Error)]
pub enum ExternalInteractiveError {
    #[error(
        "external interactive limits are zero, inconsistent, or exceed the one-relaunch policy"
    )]
    InvalidLimits,
    #[error("external interactive request has invalid {field}")]
    InvalidRequest { field: &'static str },
    #[error("external interactive target URL contains credentials")]
    TargetCredentialsDisallowed,
    #[error("proxy bypass entries require an explicit proxy endpoint")]
    ProxyBypassWithoutProxy,
    #[error("external interactive rendering requires a cell backend, but selected {backend:?}")]
    UnsupportedBackend { backend: Backend },
    #[error("external interactive event is unsupported: {event:?}")]
    UnsupportedEvent {
        event: ExternalInteractiveUnsupportedEvent,
    },
    #[error("external interactive resize cannot be represented safely")]
    ResizeOverflow,
    #[error("external interactive ANSI output used {actual} bytes, exceeding {maximum}")]
    OutputLimit { actual: usize, maximum: usize },
    #[error("external interactive event quota was exhausted")]
    EventLimit,
    #[error("external interactive counter space was exhausted")]
    CounterExhausted,
    #[error("external interactive lifecycle was cancelled")]
    Cancelled,
    #[error("external interactive navigation failed: {message}")]
    NavigationFailed { message: String },
    #[error("external interactive recovery exhausted its {max_relaunches} relaunch budget")]
    RecoveryExhausted { max_relaunches: usize },
    #[error("external interactive recovery cleanup failed: {cleanup}")]
    RecoveryCleanup {
        cleanup: Box<ExternalInteractiveCleanupError>,
    },
    #[error("external interactive state was unavailable")]
    StateUnavailable,
    #[error("external interactive launch task failed: {message}")]
    BlockingTask { message: String },
    #[error("external interactive URL is invalid: {0}")]
    Url(#[from] url::ParseError),
    #[error("external interactive browser lifecycle failed: {0}")]
    Engine(#[from] ExternalEngineError),
    #[error("external interactive CDP operation failed: {0}")]
    Cdp(#[from] CdpError),
    #[error("external interactive frame projection failed: {0}")]
    Frame(#[from] ExternalFrameError),
    #[error("external interactive input dispatch failed: {0}")]
    Input(#[from] ExternalInputError),
    #[error("external interactive event source failed: {0}")]
    Interactive(#[source] Box<InteractiveError>),
    #[error("external interactive terminal I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("external interactive terminal operation failed: {0}")]
    Platform(#[from] PlatformError),
    #[error("external interactive operation failed: {operation}; cleanup also failed: {cleanup}")]
    OperationAndCleanup {
        operation: Box<ExternalInteractiveError>,
        cleanup: Box<ExternalInteractiveCleanupError>,
    },
    #[error("external interactive cleanup failed: {0}")]
    Cleanup(#[source] ExternalInteractiveCleanupError),
    #[error(
        "external interactive operation failed: {operation}; terminal restore also failed: {restore}"
    )]
    OperationAndRestore {
        operation: Box<ExternalInteractiveError>,
        restore: PlatformError,
    },
    #[error("external interactive terminal restore failed: {0}")]
    TerminalRestore(#[source] PlatformError),
}

impl From<InteractiveError> for ExternalInteractiveError {
    fn from(error: InteractiveError) -> Self {
        Self::Interactive(Box::new(error))
    }
}

/// Bounded, generation-aware screenshot projection owned by one interactive Chrome session.
///
/// This adapter neither opens Chrome nor decodes PNG itself. It delegates caller-supplied CDP
/// screenshot data to [`ExternalFrameSequence`], retaining only the last accepted cell baseline.
/// The live runner uses [`Self::project_next_png_base64_controlled`] so every captured frame has a
/// strictly increasing local generation; the explicit-generation entry point is available for
/// callers that already own a frame ordering boundary.
#[derive(Debug)]
pub struct ExternalInteractiveFrameAdapter {
    capabilities: TerminalCapabilities,
    requested_backend: Backend,
    selected_backend: Backend,
    columns: u16,
    rows: u16,
    decode_limits: ExternalFrameDecodeLimits,
    projection_limits: ProjectionLimits,
    sequence_limits: ExternalFrameSequenceLimits,
    max_ansi_bytes: usize,
    sequence: ExternalFrameSequence,
    issued_generation: u64,
}

impl ExternalInteractiveFrameAdapter {
    /// Creates an in-memory projection adapter for one caller-owned interactive terminal.
    pub fn new(
        capabilities: TerminalCapabilities,
        requested_backend: Backend,
        columns: u16,
        rows: u16,
        decode_limits: ExternalFrameDecodeLimits,
        projection_limits: ProjectionLimits,
        sequence_limits: ExternalFrameSequenceLimits,
    ) -> Result<Self, ExternalInteractiveError> {
        if columns == 0 || rows == 0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "terminal geometry",
            });
        }
        validate_frame_limits(decode_limits, projection_limits, sequence_limits)?;
        let selected_backend =
            capabilities.select_safe_backend(requested_backend, TerminalBackendFeedback::Initial);
        if !matches!(
            selected_backend,
            Backend::Cells | Backend::Halfblock | Backend::Quadrant | Backend::Braille
        ) {
            return Err(ExternalInteractiveError::UnsupportedBackend {
                backend: selected_backend,
            });
        }
        let max_ansi_bytes = projection_limits
            .max_output_bytes
            .min(sequence_limits.max_output_bytes);
        if max_ansi_bytes == 0 {
            return Err(ExternalInteractiveError::InvalidLimits);
        }
        let projection_limits = ProjectionLimits {
            max_output_bytes: max_ansi_bytes,
            ..projection_limits
        };
        let sequence_limits = ExternalFrameSequenceLimits {
            max_output_bytes: max_ansi_bytes,
            ..sequence_limits
        };

        Ok(Self {
            capabilities,
            requested_backend,
            selected_backend,
            columns,
            rows,
            decode_limits,
            projection_limits,
            sequence_limits,
            max_ansi_bytes,
            sequence: ExternalFrameSequence::new(),
            issued_generation: 0,
        })
    }

    /// Returns the capability-selected cell projection backend.
    pub const fn selected_backend(&self) -> Backend {
        self.selected_backend
    }

    /// Returns the active terminal cell geometry.
    pub const fn columns(&self) -> u16 {
        self.columns
    }

    /// Returns the active terminal cell geometry.
    pub const fn rows(&self) -> u16 {
        self.rows
    }

    /// Returns the last accepted generation from the underlying bounded frame sequence.
    pub const fn latest_generation(&self) -> Option<u64> {
        self.sequence.latest_generation()
    }

    /// Returns the last known-good cell projection, if one has been accepted.
    pub fn previous(&self) -> Option<&Surface> {
        self.sequence.previous()
    }

    /// Invalidates the retained terminal baseline after an already-applied viewport resize.
    pub fn resize_controlled(
        &mut self,
        columns: u16,
        rows: u16,
        control: &TerminalTransactionControl<'_>,
    ) -> Result<bool, ExternalInteractiveError> {
        if columns == 0 || rows == 0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "resize geometry",
            });
        }
        let changed = self.sequence.resize_controlled(columns, rows, control)?;
        self.columns = columns;
        self.rows = rows;
        Ok(changed)
    }

    /// Drops the retained baseline after an observed browser recovery or clean session teardown.
    pub fn reset_controlled(
        &mut self,
        control: &TerminalTransactionControl<'_>,
    ) -> Result<bool, ExternalInteractiveError> {
        Ok(self.sequence.reset_controlled(control)?)
    }

    /// Projects one CDP base64 screenshot using the next locally issued frame generation.
    pub fn project_next_png_base64_controlled(
        &mut self,
        screenshot: &str,
        control: &TerminalTransactionControl<'_>,
    ) -> Result<ExternalFrameSequenceOutput, ExternalInteractiveError> {
        let generation = self
            .issued_generation
            .checked_add(1)
            .ok_or(ExternalInteractiveError::CounterExhausted)?;
        self.issued_generation = generation;
        self.project_png_base64_for_generation_controlled(generation, screenshot, control)
    }

    /// Projects one caller-ordered CDP base64 screenshot without reimplementing image decode.
    ///
    /// A failed stale, cancelled, decode, projection, or output-quota candidate leaves the last
    /// accepted terminal baseline and generation owned by [`ExternalFrameSequence`] unchanged.
    pub fn project_png_base64_for_generation_controlled(
        &mut self,
        generation: u64,
        screenshot: &str,
        control: &TerminalTransactionControl<'_>,
    ) -> Result<ExternalFrameSequenceOutput, ExternalInteractiveError> {
        if generation > self.issued_generation {
            self.issued_generation = generation;
        }
        self.project_with_text(generation, screenshot, control, None, None)
    }

    fn project_with_text(
        &mut self,
        generation: u64,
        screenshot: &str,
        control: &TerminalTransactionControl<'_>,
        text: Option<&TextLayer>,
        overlay: Option<&dyn PageOverlay>,
    ) -> Result<ExternalFrameSequenceOutput, ExternalInteractiveError> {
        self.issued_generation = self.issued_generation.max(generation);
        let output = self.sequence.push_png_base64_with_overlay_controlled(
            generation,
            screenshot,
            &self.capabilities,
            ExternalFrameOptions::new(
                self.requested_backend,
                self.columns,
                self.rows,
                self.decode_limits,
                self.projection_limits,
                self.sequence_limits,
            ),
            control,
            |surface| {
                if let Some(layer) = text {
                    layer.overlay(surface)?;
                }
                if let Some(layer) = overlay {
                    layer.cells(
                        surface,
                        self.capabilities.color == tg_terminal::ColorLevel::Monochrome,
                    )?;
                }
                Ok(())
            },
        )?;
        if output.output().len() > self.max_ansi_bytes {
            return Err(ExternalInteractiveError::OutputLimit {
                actual: output.output().len(),
                maximum: self.max_ansi_bytes,
            });
        }
        Ok(output)
    }
}

fn validate_frame_limits(
    frame_decode: ExternalFrameDecodeLimits,
    projection: ProjectionLimits,
    sequence: ExternalFrameSequenceLimits,
) -> Result<(), ExternalInteractiveError> {
    if frame_decode.max_base64_bytes == 0
        || frame_decode.max_png_bytes == 0
        || frame_decode.max_width == 0
        || frame_decode.max_height == 0
        || frame_decode.max_pixels == 0
        || frame_decode.max_decoded_bytes == 0
        || projection.max_cells == 0
        || projection.max_pixels == 0
        || projection.max_output_bytes == 0
        || sequence.max_operations == 0
        || sequence.max_output_bytes == 0
    {
        return Err(ExternalInteractiveError::InvalidLimits);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutDensity {
    Readable,
    Balanced,
    Overview,
}

impl LayoutDensity {
    const fn ratio(self) -> (u32, u32) {
        match self {
            Self::Readable => (1, 1),
            Self::Balanced => (3, 2),
            Self::Overview => (2, 1),
        }
    }

    const fn zoom_in(self) -> Option<Self> {
        match self {
            Self::Readable => None,
            Self::Balanced => Some(Self::Readable),
            Self::Overview => Some(Self::Balanced),
        }
    }

    const fn zoom_out(self) -> Option<Self> {
        match self {
            Self::Readable => Some(Self::Balanced),
            Self::Balanced => Some(Self::Overview),
            Self::Overview => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZoomDirection {
    In,
    Out,
}

struct ExternalInteractiveState {
    target: Url,
    launch_options: ExternalEngineLaunchOptions,
    viewport: ExternalEngineViewport,
    device_scale: f64,
    columns: u16,
    rows: u16,
    horizontal_samples: u32,
    vertical_samples: u32,
    layout_density: Option<LayoutDensity>,
    input: ExternalInputAdapter,
    frame: ExternalInteractiveFrameAdapter,
    language: crate::UiLanguage,
    controls: Controls,
    local_keys: controls::LocalKeys,
    tabs: tabs::Tabs,
    screen_rows: u16,
    default_density: Option<LayoutDensity>,
    hybrid: bool,
    native: Option<BandRenderer>,
    custom_viewport: bool,
    hints: Option<hints::Hints>,
    find: Option<find::Find>,
    pacing: live::Pacing,
    last_png: Option<String>,
    clear_image: bool,
}

impl ExternalInteractiveState {
    fn invalidate_image(&mut self) {
        self.last_png = None;
        self.clear_image = true;
    }
    fn dense_size(&self, columns: u16, rows: u16, density: LayoutDensity) -> (u32, u32) {
        let size = if self.hybrid {
            PixelSize {
                width: u32::from(columns) * 7,
                height: u32::from(page_rows(rows)) * 15,
            }
        } else {
            PixelSize::terminal(columns, page_rows(rows))
        };
        let (m, d) = match density {
            LayoutDensity::Readable => (4, 5),
            LayoutDensity::Balanced => (1, 1),
            LayoutDensity::Overview => (5, 4),
        };
        let limit = (4096.0 / self.device_scale).floor().clamp(1., 4096.) as u32;
        (
            (size.width * m / d).clamp(1, limit),
            (size.height * m / d).clamp(1, limit),
        )
    }

    fn from_request(
        request: &ExternalRenderRequest,
        limits: &ExternalInteractiveLimits,
        options: InteractiveOptions,
    ) -> Result<Self, ExternalInteractiveError> {
        limits.validate()?;
        if request.terminal_columns == 0 || request.terminal_rows == 0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "terminal geometry",
            });
        }
        if request.limits.max_bytes == 0 || request.limits.max_cells == 0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "render limits",
            });
        }
        if !request.viewport.device_scale.is_finite() || request.viewport.device_scale <= 0.0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "device scale",
            });
        }

        let home = request.target == "about:newtab";
        let target = Url::parse(if home { ABOUT_BLANK } else { &request.target })?;
        if !target.username().is_empty() || target.password().is_some() {
            return Err(ExternalInteractiveError::TargetCredentialsDisallowed);
        }
        let viewport =
            ExternalEngineViewport::new(request.viewport.width, request.viewport.height)?;
        let selected_backend = request
            .capabilities
            .select_safe_backend(request.backend, TerminalBackendFeedback::Initial);
        if !matches!(
            selected_backend,
            Backend::Cells | Backend::Halfblock | Backend::Quadrant | Backend::Braille
        ) {
            return Err(ExternalInteractiveError::UnsupportedBackend {
                backend: selected_backend,
            });
        }
        let (horizontal_samples, vertical_samples) = projection_samples(selected_backend);
        let layout_density = infer_layout_density(
            viewport,
            request.terminal_columns,
            request.terminal_rows,
            horizontal_samples,
            vertical_samples,
        );
        let max_ansi_bytes = request
            .limits
            .max_bytes
            .min(limits.projection.max_output_bytes)
            .min(limits.sequence.max_output_bytes);
        let max_cells = request.limits.max_cells.min(limits.projection.max_cells);
        if max_ansi_bytes == 0 || max_cells == 0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "effective output limits",
            });
        }
        let projection_limits = ProjectionLimits {
            max_cells,
            max_pixels: limits.projection.max_pixels,
            max_output_bytes: max_ansi_bytes,
        };
        let sequence_limits = ExternalFrameSequenceLimits {
            max_operations: limits.sequence.max_operations,
            max_output_bytes: max_ansi_bytes,
        };
        let tabs = tabs::Tabs::new(&target, &options.initial_tabs, options.freeze_background)?;
        let rows = tabs.rows(request.terminal_rows);
        let native = options.graphics.map(|protocol| {
            let mode = match protocol {
                GraphicsProtocol::Kitty => Protocol::Kitty,
                GraphicsProtocol::Sixel => Protocol::Sixel,
            };
            BandRenderer::new(mode, (std::process::id() & 0x01ff_ffff) * 32 + 1)
        });
        let layout_density = if options.custom_viewport {
            None
        } else if native.is_some() || options.hybrid {
            Some(LayoutDensity::Balanced)
        } else {
            layout_density
        };
        let input = input_adapter(request.terminal_columns, rows, viewport)?;
        let launch_options = launch_options(&request.policies)?;
        let frame = ExternalInteractiveFrameAdapter::new(
            request.capabilities,
            request.backend,
            request.terminal_columns,
            page_rows(rows),
            limits.frame_decode,
            projection_limits,
            sequence_limits,
        )?;

        let mut state = Self {
            tabs,
            native,
            hybrid: options.hybrid,
            custom_viewport: options.custom_viewport,
            default_density: layout_density,
            screen_rows: request.terminal_rows,
            hints: None,
            find: None,
            pacing: live::Pacing::new(options.max_fps)?,
            last_png: None,
            clear_image: true,
            target,
            launch_options,
            viewport,
            device_scale: request.viewport.device_scale,
            columns: request.terminal_columns,
            rows,
            horizontal_samples,
            vertical_samples,
            layout_density,
            input,
            frame,
            language: options.language,
            controls: Controls::new(options, home),
            local_keys: controls::LocalKeys::default(),
        };
        if !state.custom_viewport
            && (state.hybrid || state.native.is_some() || rows != request.terminal_rows)
        {
            let (viewport, input) = state.prepare_resize(state.columns, rows)?;
            state.viewport = viewport;
            state.input = input;
        }
        Ok(state)
    }

    fn prepare_resize(
        &self,
        columns: u16,
        rows: u16,
    ) -> Result<(ExternalEngineViewport, ExternalInputAdapter), ExternalInteractiveError> {
        if columns == 0 || rows == 0 {
            return Err(ExternalInteractiveError::InvalidRequest {
                field: "resize geometry",
            });
        }
        let (width, height) = match self.layout_density {
            Some(density) if self.hybrid || self.native.is_some() => {
                self.dense_size(columns, rows, density)
            }
            None if self.custom_viewport => (self.viewport.width(), self.viewport.height()),
            Some(density) => (
                layout_dimension(columns, self.horizontal_samples, density),
                layout_dimension(rows, self.vertical_samples, density),
            ),
            None => (
                scaled_viewport_dimension(self.viewport.width(), self.columns, columns)?,
                scaled_viewport_dimension(self.viewport.height(), self.rows, rows)?,
            ),
        };
        let viewport = ExternalEngineViewport::new(width, height)?;
        let input = input_adapter(columns, rows, viewport)?;
        Ok((viewport, input))
    }

    fn prepare_zoom(
        &self,
        direction: ZoomDirection,
    ) -> Result<
        Option<(ExternalEngineViewport, ExternalInputAdapter, LayoutDensity)>,
        ExternalInteractiveError,
    > {
        let Some(current) = self.layout_density else {
            return Ok(None);
        };
        let next = match direction {
            ZoomDirection::In => current.zoom_in(),
            ZoomDirection::Out => current.zoom_out(),
        };
        let Some(next) = next else {
            return Ok(None);
        };
        let (width, height) = if self.hybrid || self.native.is_some() {
            self.dense_size(self.columns, self.rows, next)
        } else {
            (
                layout_dimension(self.columns, self.horizontal_samples, next),
                layout_dimension(self.rows, self.vertical_samples, next),
            )
        };
        let viewport = ExternalEngineViewport::new(width, height)?;
        let input = input_adapter(self.columns, self.rows, viewport)?;
        Ok(Some((viewport, input, next)))
    }

    fn commit_resize(
        &mut self,
        viewport: ExternalEngineViewport,
        input: ExternalInputAdapter,
        columns: u16,
        rows: u16,
        control: &TerminalTransactionControl<'_>,
    ) -> Result<(), ExternalInteractiveError> {
        let _resized = self
            .frame
            .resize_controlled(columns, page_rows(rows), control)?;
        self.controls.resize(columns, rows.saturating_sub(1));
        self.invalidate_image();
        self.viewport = viewport;
        self.columns = columns;
        self.rows = rows;
        self.input = input;
        Ok(())
    }

    fn commit_zoom(
        &mut self,
        viewport: ExternalEngineViewport,
        input: ExternalInputAdapter,
        density: LayoutDensity,
        control: &TerminalTransactionControl<'_>,
    ) -> Result<(), ExternalInteractiveError> {
        self.frame.reset_controlled(control)?;
        self.invalidate_image();
        self.viewport = viewport;
        self.input = input;
        self.layout_density = Some(density);
        Ok(())
    }
}

struct RunningExternalEngine {
    process: ExternalEngineProcess,
    cdp: CdpSession,
    target_session_id: String,
    feed: live::Feed,
    world: crate::isolated::MeasurementWorld,
}

/// Runs one testable external-Chrome interaction loop over a caller-owned event stream and writer.
///
/// The stream must already contain decoded [`InteractiveEvent`] values. Only terminal
/// [`InputEvent`] values are forwarded to CDP; every other ordinary unsupported event is rejected
/// with [`ExternalInteractiveError::UnsupportedEvent`].
pub async fn run_external_interactive<S, W>(
    request: ExternalRenderRequest,
    events: S,
    writer: &mut W,
    cancellation: &Cancellation,
    limits: ExternalInteractiveLimits,
) -> Result<ExternalInteractiveReport, ExternalInteractiveError>
where
    S: Stream<Item = Result<InteractiveEvent, InteractiveError>> + Unpin,
    W: Write + ?Sized,
{
    run_with_options(
        request,
        events,
        writer,
        cancellation,
        limits,
        InteractiveOptions::default(),
        false,
    )
    .await
}

async fn run_with_options<S, W>(
    request: ExternalRenderRequest,
    mut events: S,
    writer: &mut W,
    cancellation: &Cancellation,
    limits: ExternalInteractiveLimits,
    options: InteractiveOptions,
    live_terminal: bool,
) -> Result<ExternalInteractiveReport, ExternalInteractiveError>
where
    S: Stream<Item = Result<InteractiveEvent, InteractiveError>> + Unpin,
    W: Write + ?Sized,
{
    let start_reader = options.reader;
    let mut state = ExternalInteractiveState::from_request(&request, &limits, options)?;
    if cancellation.is_cancelled() {
        return Ok(ExternalInteractiveReport {
            reason: ExternalInteractiveExitReason::Cancelled,
            events_processed: 0,
            frames_written: 0,
            relaunches: 0,
        });
    }

    let mut first = None;
    if live_terminal && request.target == "about:newtab" {
        match start::prompt(
            &mut state,
            &mut events,
            writer,
            cancellation,
            limits.max_events,
        )
        .await?
        {
            start::Start::Exit(reason) => return Ok(report(reason, 0, 0, 0)),
            start::Start::Dispatch(event) => first = Some(Ok(event)),
            start::Start::Navigate => {}
        }
    }
    let mut events = futures_util::stream::iter(first).chain(events);
    let startup = {
        let cols = state.columns;
        let budget = state.frame.max_ansi_bytes;
        let language = state.language;
        let opening = open_running_engine(
            &mut state,
            &limits,
            cancellation,
            live_terminal && !start_reader,
        );
        tokio::pin!(opening);
        tokio::select! {
            result=&mut opening=>result,
            _=tokio::time::sleep(Duration::from_millis(450)),if live_terminal=>{
                let text = language.pick(" Loading page...  Ctrl-C to stop "," 페이지를 여는 중...  Ctrl-C 중지 ");
                let loading=format!("\x1b[1;1H\x1b[0m\x1b[2K\x1b[7m{}\x1b[0m",tab_ui::fit(text,usize::from(cols)));
                publish(writer,loading.as_bytes(),budget)?;
                opening.await
            }
        }
    };
    let mut running = match startup {
        Ok(engine) => Some(engine),
        Err(
            ExternalInteractiveError::Cancelled
            | ExternalInteractiveError::Engine(ExternalEngineError::Cancelled),
        ) if cancellation.is_cancelled() => {
            return Ok(report(ExternalInteractiveExitReason::Cancelled, 0, 0, 0));
        }
        Err(e) => return Err(e),
    };
    let mut progress = Progress {
        live_terminal,
        report: report(ExternalInteractiveExitReason::Cancelled, 0, 0, 0),
    };
    // The browser and the terminal guard remain owned outside the interruptible
    // operation. A cancelled CDP wait follows the same explicit cleanup path.
    let reason = tokio::select! {
        biased;
        _=cancellation.cancelled()=>Ok(ExternalInteractiveExitReason::Cancelled),
        outcome=async {
            if start_reader && state.shows_page()
                && let Some(engine) = &mut running
            {
                state.open_reader(engine).await;
            }
            Box::pin(run_loop(&mut running,&mut state,&mut events,writer,cancellation,&limits,&mut progress)).await
        }=>outcome,
    };
    let operation = reason.map(|reason| ExternalInteractiveReport {
        reason,
        ..progress.report
    });
    let graphics_cleanup = if let Some(native) = &mut state.native {
        let erase = native.reset();
        if erase.is_empty() {
            Ok(())
        } else {
            publish(writer, &erase, state.frame.max_ansi_bytes)
        }
    } else {
        Ok(())
    };
    let operation = operation.and_then(|report| graphics_cleanup.map(|_| report));
    let cleanup = match running {
        Some(running) => cleanup_resources(Some(running.cdp), running.process).await,
        None => Ok(()),
    };
    preserve_operation_cleanup(operation, cleanup)
}

/// Runs the external interactive loop through the real crossterm event adapter and terminal guard.
///
/// The wrapper scopes the stdout lock to the active terminal lifetime, then preserves a restore
/// failure alongside the loop result instead of discarding either error.
pub async fn run_external_interactive_terminal(
    request: ExternalRenderRequest,
    cancellation: &Cancellation,
    limits: ExternalInteractiveLimits,
) -> Result<ExternalInteractiveReport, ExternalInteractiveError> {
    run_terminal_with_options(request, cancellation, limits, InteractiveOptions::default()).await
}

/// Run through the real terminal guard with preferences from the CLI.
pub async fn run_terminal_with_options(
    request: ExternalRenderRequest,
    cancellation: &Cancellation,
    limits: ExternalInteractiveLimits,
    options: InteractiveOptions,
) -> Result<ExternalInteractiveReport, ExternalInteractiveError> {
    let mut guard = TerminalGuard::enter_buttons_only()?;
    // Watch for Ctrl-C / SIGTERM / SIGHUP and cancel the loop so the browser, CDP
    // connection, and terminal state are cleaned up when the process is signalled.
    let signal_cancellation = cancellation.clone();
    let signal_task = tokio::spawn(async move {
        // Cancel on both a received signal and a monitoring failure (registration error or a
        // closed signal stream) so browser, CDP, and terminal cleanup still runs.
        let _ = shutdown_signal().await;
        signal_cancellation.cancel();
    });
    let operation = {
        let stdout = io::stdout();
        let mut writer = stdout.lock();
        let session_cancel = cancellation.child();
        let (events, pump) =
            external_crossterm_events(session_cancel.clone(), crossterm::event::EventStream::new());
        let mut session = Box::pin(run_with_options(
            request,
            events,
            &mut writer,
            &session_cancel,
            limits,
            options,
            true,
        ));
        tokio::select! {
            result=&mut session=>result,
            was_quit=pump=>{
                let result = session.await;
                result.map(|mut report| {
                    if was_quit {report.reason=ExternalInteractiveExitReason::Quit;}
                    report
                })
            }
        }
    };
    signal_task.abort();
    let restore = guard.restore();
    preserve_terminal_restore(operation, restore)
}

struct Progress {
    live_terminal: bool,
    report: ExternalInteractiveReport,
}

async fn run_loop<S, W>(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    events: &mut S,
    writer: &mut W,
    cancellation: &Cancellation,
    limits: &ExternalInteractiveLimits,
    progress: &mut Progress,
) -> Result<ExternalInteractiveExitReason, ExternalInteractiveError>
where
    S: Stream<Item = Result<InteractiveEvent, InteractiveError>> + Unpin,
    W: Write + ?Sized,
{
    let clock = SystemClock::default();
    let live_terminal = progress.live_terminal;
    let stats = &mut progress.report;
    let mut crash_poll = tokio::time::interval(limits.crash_poll_interval);
    crash_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut refresh = Refresh::new();
    let mut action = Action::Render;
    let mut last_controls = Vec::new();
    let mut focused = true;
    let mut fallback_at = None;
    let reason = loop {
        if cancellation.is_cancelled() {
            break ExternalInteractiveExitReason::Cancelled;
        }
        match action {
            Action::Quit => break ExternalInteractiveExitReason::Quit,
            Action::Render => {
                let started = Instant::now();
                let streamed = running
                    .as_ref()
                    .is_some_and(|engine| engine.feed.pending.is_some());
                if let Some(engine) = running.as_mut()
                    && engine.feed.pending.is_none()
                    && engine.feed.active
                {
                    engine.stop_feed().await?;
                }
                let changed = render_view(
                    running,
                    state,
                    writer,
                    cancellation,
                    &clock,
                    &mut last_controls,
                )
                .await?;
                if changed {
                    state.pacing.painted(streamed.then_some(started));
                    if streamed && let Some(engine) = running.as_mut() {
                        engine.feed.published(started, Instant::now());
                    }
                    increment(&mut stats.frames_written)?;
                }
                refresh.painted(changed);
                fallback_at = None;
            }
            Action::Controls => {
                let mut out = Vec::new();
                state.draw_controls(&mut out)?;
                if out != last_controls {
                    publish(writer, &out, state.frame.max_ansi_bytes)?;
                    last_controls = out;
                }
            }
            Action::Ignore | Action::Forward => {}
        }
        action = Action::Ignore;
        let visible = focused
            && state.shows_page()
            && state.controls.address.is_none()
            && state.hints.is_none()
            && state.find.is_none();
        let engine = running
            .as_mut()
            .ok_or(ExternalInteractiveError::StateUnavailable)?;
        engine.update_feed(live_terminal && visible).await?;
        let deadline = if engine.feed.pending.is_some() {
            Some(state.pacing.next(Instant::now()))
        } else if engine.feed.active {
            fallback_at.or_else(|| engine.feed.verification(&state.pacing))
        } else {
            Some(refresh.deadline)
        };
        let event = tokio::select! {
            _ = cancellation.cancelled()=>break ExternalInteractiveExitReason::Cancelled,
            _ = crash_poll.tick()=>None,
            _ = tokio::time::sleep_until(deadline.unwrap_or(refresh.deadline)), if visible && deadline.is_some()=>{
                action=Action::Render;
                None
            },
            message=engine.cdp.receive_event()=>{
                match message {
                    Ok(event) if event.method=="Page.screencastFrame"=>{
                        if engine.accept_frame(event).await? && state.pacing.ready(Instant::now()) {
                            action=Action::Render;
                        }
                    }
                    Ok(event) if event.method == "Page.javascriptDialogOpening" => {
                        if event.session_id.as_ref() == Some(&engine.target_session_id) {
                            state.controls.notice = Some("Page dialog dismissed");
                            action = Action::Controls;
                        }
                    }
                    Ok(event) if matches!(event.method.as_str(), "Page.loadEventFired" | "Page.navigatedWithinDocument") => {
                        if let Some(session) = event.session_id.as_deref() {
                            state.refresh_location(&mut engine.cdp, session).await?;
                            action = Action::Controls;
                        }
                    }
                    Ok(event)=>{
                        if event.method == "Page.frameNavigated" &&
                            event.session_id.as_ref()==Some(&engine.target_session_id) &&
                            event.params["frame"].get("parentId").is_none() {
                            engine.world.reset();
                        }
                        if state.metadata(&event,&engine.target_session_id) {
                            action=state.sync_tabs(engine,cancellation,&clock).await?;
                        } else if matches!(event.method.as_str(),"Target.targetInfoChanged"|"Page.frameNavigated") {
                            action=Action::Controls;
                        }
                    }
                    Err(CdpError::Timeout)=>{}
                    Err(e)=>{
                        if recover_if_browser_exited(running,state,limits,cancellation,&clock,&mut stats.relaunches).await?{
                            action=Action::Render;
                        }else{return Err(e.into());}
                    }
                }
                continue;
            },
            event=events.next()=>{
                let Some(event)=event else{break ExternalInteractiveExitReason::EndOfInput;};
                if stats.events_processed>=limits.max_events{return Err(ExternalInteractiveError::EventLimit);}
                increment(&mut stats.events_processed)?;
                Some(event?)
            }
        };
        if recover_if_browser_exited(
            running,
            state,
            limits,
            cancellation,
            &clock,
            &mut stats.relaunches,
        )
        .await?
        {
            action = Action::Render;
        }
        match event {
            None => continue,
            Some(InteractiveEvent::Quit) => break ExternalInteractiveExitReason::Quit,
            Some(InteractiveEvent::Input(ShellInputEvent::Terminal(input))) => {
                if let InputEvent::Focus(value) = &input {
                    focused = *value;
                }
                let incoming = handle_input(running, state, &input, cancellation, &clock).await?;
                if matches!(incoming, Action::Forward) || matches!(input, InputEvent::Focus(_)) {
                    match dispatch_terminal_input(running, state, &input, cancellation).await {
                        Err(ExternalInteractiveError::Input(error))
                            if live_terminal && matches!(input, InputEvent::Paste(_)) =>
                        {
                            state.controls.notice = Some(match error {
                                ExternalInputError::TextLimit { .. } => {
                                    "Paste rejected (over 64 KiB)"
                                }
                                ExternalInputError::TextContainsNul => "Paste rejected (NUL byte)",
                                other => return Err(other.into()),
                            });
                            action = Action::Controls;
                            continue;
                        }
                        result => result?,
                    }
                    let release = matches!(
                        input,
                        InputEvent::Key {
                            kind: KeyEventKind::Release,
                            ..
                        }
                    );
                    if running.as_ref().is_some_and(|r| r.feed.active) {
                        if !release {
                            state.pacing.interacted(Instant::now());
                            if let Some(engine) = running.as_mut() {
                                // A queued picture predates this input. Wait for a fresh
                                // frame, or the existing fallback capture if none arrives.
                                engine.feed.pending = None;
                            }
                        }
                        // A few Chrome builds can accept a stream request but never
                        // deliver a frame. Keep input responsive in that case.
                        fallback_at
                            .get_or_insert_with(|| Instant::now() + Duration::from_millis(180));
                    } else if focused && refresh.after_input(release) {
                        action = Action::Render;
                    }
                } else if !matches!(action, Action::Render) || matches!(incoming, Action::Quit) {
                    action = incoming;
                }
                if matches!(action, Action::Render) {
                    refresh.delay = Refresh::ACTIVE / 2;
                }
            }
            Some(InteractiveEvent::Input(ShellInputEvent::Ime(_))) => {
                return Err(ExternalInteractiveError::UnsupportedEvent {
                    event: ExternalInteractiveUnsupportedEvent::ImeComposition,
                });
            }
            Some(InteractiveEvent::Resize { columns, rows }) => {
                if let Some(engine) = running.as_mut() {
                    state.cancel_hints(engine).await?;
                    engine.stop_feed().await?;
                }
                apply_resize(running, state, columns, rows, cancellation, &clock).await?;
                if let Some(find) = &mut state.find
                    && find.result.is_some()
                    && let Some(engine) = running.as_mut()
                {
                    let mut page = engine.cdp.session(engine.target_session_id.clone())?;
                    find.seek(&mut page, 0).await?;
                    state.last_png = None;
                }
                action = Action::Render;
            }
            Some(InteractiveEvent::Unsupported(_)) if live_terminal => continue,
            Some(InteractiveEvent::Unsupported(feature)) => {
                return Err(ExternalInteractiveError::UnsupportedEvent {
                    event: ExternalInteractiveUnsupportedEvent::InteractiveFeature(feature),
                });
            }
        }
    };
    Ok(reason)
}

// A click, wheel event or a delayed script can paint after the CDP response.
// Bound repeated captures, back off on static pages, and pause for local panels.
struct Refresh {
    deadline: Instant,
    delay: Duration,
    last_input_paint: Option<Instant>,
}

impl Refresh {
    const ACTIVE: Duration = Duration::from_millis(80);
    const IDLE: Duration = Duration::from_secs(1);
    const BURST: Duration = Duration::from_millis(40);

    fn new() -> Self {
        Self {
            deadline: Instant::now(),
            delay: Self::ACTIVE,
            last_input_paint: None,
        }
    }

    fn painted(&mut self, changed: bool) {
        self.delay = if changed {
            Self::ACTIVE
        } else {
            (self.delay * 2).min(Self::IDLE)
        };
        self.deadline = Instant::now() + self.delay;
    }

    fn after_input(&mut self, release: bool) -> bool {
        let now = Instant::now();
        self.delay = Self::ACTIVE;
        self.deadline = self.deadline.min(now + Self::BURST);
        if release
            || self
                .last_input_paint
                .is_some_and(|last| now.duration_since(last) < Self::BURST)
        {
            return false;
        }
        self.last_input_paint = Some(now);
        true
    }
}

async fn open_running_engine(
    state: &mut ExternalInteractiveState,
    limits: &ExternalInteractiveLimits,
    cancellation: &Cancellation,
    progressive: bool,
) -> Result<RunningExternalEngine, ExternalInteractiveError> {
    let mut options = state.launch_options.clone();
    options.viewport = Some(crate::external::browser_window(state.viewport)?);
    let process = launch_process(options, cancellation.clone()).await?;
    let endpoint = process.endpoint().websocket_url();
    let connection = tokio::select! {
        _=cancellation.cancelled()=>Err(ExternalInteractiveError::Cancelled),
        result=CdpSession::connect(&endpoint,limits.cdp.clone())=>result.map_err(ExternalInteractiveError::Cdp),
    };
    let mut cdp = match connection {
        Ok(cdp) => cdp,
        Err(error) => return Err(finish_startup_failure(error, None, process).await),
    };
    cdp.set_auto_dismiss_dialogs(true);
    let configured = tokio::select! {
        _=cancellation.cancelled()=>Err(ExternalInteractiveError::Cancelled),
        result=configure_target(&mut cdp,state,progressive)=>result,
    };
    let target_session_id = match configured {
        Ok(session_id) => session_id,
        Err(operation) => return Err(finish_startup_failure(operation, Some(cdp), process).await),
    };
    Ok(RunningExternalEngine {
        process,
        cdp,
        target_session_id,
        feed: live::Feed::default(),
        world: crate::isolated::MeasurementWorld::default(),
    })
}

async fn configure_target(
    cdp: &mut CdpSession,
    state: &mut ExternalInteractiveState,
    progressive: bool,
) -> Result<String, ExternalInteractiveError> {
    let mut target = cdp.attach_first_page().await?;
    let id = target
        .target_id()
        .ok_or(CdpError::InvalidResponse("targetId"))?
        .to_owned();
    let session = target.session_id().to_owned();
    target.page_enable().await?;
    target
        .set_device_metrics(
            state.viewport.width(),
            state.viewport.height(),
            state.device_scale,
        )
        .await?;
    let navigation = target.navigate(state.target.as_str()).await?;
    if navigation
        .error_text
        .as_deref()
        .is_some_and(|message| !message.is_empty())
    {
        state.controls.notice = Some("Could not load page");
    } else if progressive && navigation.loader_id.is_some() {
        // A slow image or deferred script must not hold the graphical page
        // hostage. The live compositor stream supplies all later paints.
        if let Ok(result) = tokio::time::timeout(
            Duration::from_millis(350),
            target.wait_for_event("Page.domContentEventFired"),
        )
        .await
        {
            result?;
        }
    } else if navigation.loader_id.is_some() {
        match target.wait_for_load().await {
            Ok(_) | Err(CdpError::Timeout) => {}
            Err(error) => return Err(error.into()),
        }
    }
    state.hints = None;
    state.find = None;
    state.tabs.bind(id, session.clone());
    tabs::discover(cdp).await?;
    Ok(session)
}

async fn dispatch_terminal_input(
    running: &mut Option<RunningExternalEngine>,
    state: &ExternalInteractiveState,
    input: &InputEvent,
    cancellation: &Cancellation,
) -> Result<(), ExternalInteractiveError> {
    if cancellation.is_cancelled() {
        return Err(ExternalInteractiveError::Cancelled);
    }
    let running = running
        .as_mut()
        .ok_or(ExternalInteractiveError::StateUnavailable)?;
    let session_id = running.target_session_id.clone();
    let mut target = running.cdp.session(session_id)?;
    state
        .input
        .dispatch(&mut target, input, cancellation)
        .await?;
    Ok(())
}

async fn apply_resize(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    columns: u16,
    rows: u16,
    cancellation: &Cancellation,
    clock: &SystemClock,
) -> Result<(), ExternalInteractiveError> {
    if cancellation.is_cancelled() {
        return Err(ExternalInteractiveError::Cancelled);
    }
    state.screen_rows = rows;
    let rows = state.tabs.rows(rows);
    let (viewport, input) = state.prepare_resize(columns, rows)?;
    let running = running
        .as_mut()
        .ok_or(ExternalInteractiveError::StateUnavailable)?;
    let session_id = running.target_session_id.clone();
    {
        let mut target = running.cdp.session(session_id)?;
        target
            .set_device_metrics(viewport.width(), viewport.height(), state.device_scale)
            .await?;
    }
    let control = TerminalTransactionControl::new(cancellation, clock, None);
    state.commit_resize(viewport, input, columns, rows, &control)
}

async fn apply_zoom(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    direction: ZoomDirection,
    cancellation: &Cancellation,
    clock: &SystemClock,
) -> Result<bool, ExternalInteractiveError> {
    if cancellation.is_cancelled() {
        return Err(ExternalInteractiveError::Cancelled);
    }
    let Some((viewport, input, density)) = state.prepare_zoom(direction)? else {
        return Ok(false);
    };
    let running = running
        .as_mut()
        .ok_or(ExternalInteractiveError::StateUnavailable)?;
    let session_id = running.target_session_id.clone();
    {
        let mut target = running.cdp.session(session_id)?;
        target
            .set_device_metrics(viewport.width(), viewport.height(), state.device_scale)
            .await?;
    }
    let control = TerminalTransactionControl::new(cancellation, clock, None);
    state.commit_zoom(viewport, input, density, &control)?;
    Ok(true)
}

async fn render_current_frame<W>(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    writer: &mut W,
    cancellation: &Cancellation,
    clock: &SystemClock,
) -> Result<bool, ExternalInteractiveError>
where
    W: Write + ?Sized,
{
    if cancellation.is_cancelled() {
        return Err(ExternalInteractiveError::Cancelled);
    }
    let running = running
        .as_mut()
        .ok_or(ExternalInteractiveError::StateUnavailable)?;
    let (data, text) =
        if let Some(frozen) = state.hints.as_mut().and_then(|layer| layer.frame.take()) {
            frozen
        } else {
            let data = if let Some(data) = running.feed.pending.take() {
                data
            } else {
                capture(running, cancellation).await?
            };
            if state.hints.is_none() && state.last_png.as_deref() == Some(data.as_str()) {
                return Ok(false);
            }
            let text = if state.hybrid && state.native.is_none() {
                let mut page = running.cdp.session(running.target_session_id.clone())?;
                TextLayer::capture(&mut page, &mut running.world).await.ok()
            } else {
                None
            };
            (data, text)
        };
    let control = TerminalTransactionControl::new(cancellation, clock, None);
    let overlay: Option<&dyn PageOverlay> = if let Some(hints) = &state.hints {
        Some(hints)
    } else {
        state
            .find
            .as_ref()
            .and_then(|find| find.result.as_ref())
            .map(|result| result as &dyn PageOverlay)
    };
    let changed = if let Some(native) = &mut state.native {
        let rows = page_rows(state.rows);
        let decoded = tg_terminal::decode_external_frame_png_base64_controlled(
            &data,
            state.frame.decode_limits,
            &control,
        )?;
        let mut surface = crate::graphics::fit(decoded, PixelSize::terminal(state.columns, rows))
            .map_err(ExternalFrameError::Projection)?;
        if let Some(layer) = overlay {
            layer.pixels(&mut surface, state.columns, rows);
        }
        let out = native
            .render(&surface, state.columns, rows, state.frame.max_ansi_bytes)
            .map_err(ExternalFrameError::Projection)?;
        writer.write_all(&out)?;
        !out.is_empty()
    } else {
        let generation = state
            .frame
            .issued_generation
            .checked_add(1)
            .ok_or(ExternalInteractiveError::CounterExhausted)?;
        let frame =
            state
                .frame
                .project_with_text(generation, &data, &control, text.as_ref(), overlay)?;
        writer.write_all(frame.output())?;
        !frame.is_identical()
    };
    // Avoid retaining multi-megabyte photograph payloads solely for duplicate detection.
    if let Some(layer) = &mut state.hints {
        layer.frame = Some((data, text));
    } else {
        state.last_png = (data.len() <= 1024 * 1024).then_some(data);
    }
    Ok(changed)
}

async fn capture(
    running: &mut RunningExternalEngine,
    cancellation: &Cancellation,
) -> Result<String, ExternalInteractiveError> {
    let session_id = running.target_session_id.clone();
    let screenshot = {
        let mut target = running.cdp.session(session_id)?;
        // A new document can briefly detach the old compositor after a click or
        // history traversal. Retry only this read, never the navigation or input.
        let mut backoff = [20, 50, 100, 200].into_iter();
        loop {
            match target.capture_screenshot().await {
                Ok(frame) => break frame,
                Err(CdpError::Protocol(error))
                    if error.code == -32000
                        && matches!(
                            error.message.as_str(),
                            "Not attached to an active page"
                                | "Unable to capture screenshot"
                                | "Cannot take screenshot with 0 width."
                                | "Cannot take screenshot with 0 height."
                        ) =>
                {
                    let Some(delay) = backoff.next() else {
                        return Err(CdpError::Protocol(error).into());
                    };
                    tokio::select! {
                        _ = cancellation.cancelled() => return Err(ExternalInteractiveError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    };
    Ok(screenshot.data)
}

fn publish(
    writer: &mut (impl Write + ?Sized),
    out: &[u8],
    maximum: usize,
) -> Result<(), ExternalInteractiveError> {
    if out.len() > maximum {
        return Err(ExternalInteractiveError::OutputLimit {
            actual: out.len(),
            maximum,
        });
    }
    writer.write_all(out)?;
    writer.flush()?;
    Ok(())
}

async fn render_view(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    writer: &mut (impl Write + ?Sized),
    cancellation: &Cancellation,
    clock: &SystemClock,
    last_controls: &mut Vec<u8>,
) -> Result<bool, ExternalInteractiveError> {
    let mut output = Vec::new();
    if state.clear_image || !state.shows_page() {
        if let Some(native) = &mut state.native {
            output.extend(native.reset());
            if state.shows_page() {
                output.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");
            }
        }
        state.clear_image = false;
    }
    if let Some(palette) = &state.tabs.palette {
        palette.draw(&mut output, state.columns, page_rows(state.rows))?;
    } else {
        match &state.controls.view {
            View::Page => {
                render_current_frame(running, state, &mut output, cancellation, clock).await?;
            }
            View::Reader(reader) => reader.draw(&mut output)?,
            View::Links(links) => links.draw(
                &mut output,
                state.columns,
                state.rows.saturating_sub(1),
                state.language,
            )?,
            View::Help => help::draw(
                &mut output,
                state.columns,
                state.rows,
                state.frame.capabilities.color,
                state.target.as_str() == ABOUT_BLANK,
                state.language,
            )?,
        }
    }
    let mut controls = Vec::new();
    state.draw_controls(&mut controls)?;
    if output.is_empty() && controls == *last_controls {
        return Ok(false);
    }
    output.extend_from_slice(&controls);
    *last_controls = controls;
    publish(writer, &output, state.frame.max_ansi_bytes)?;
    Ok(true)
}

async fn recover_if_browser_exited(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    limits: &ExternalInteractiveLimits,
    cancellation: &Cancellation,
    clock: &SystemClock,
    relaunches: &mut usize,
) -> Result<bool, ExternalInteractiveError> {
    let exited = running
        .as_mut()
        .ok_or(ExternalInteractiveError::StateUnavailable)?
        .process
        .try_wait()?
        .is_some();
    if !exited {
        return Ok(false);
    }
    if *relaunches >= limits.max_relaunches {
        return Err(ExternalInteractiveError::RecoveryExhausted {
            max_relaunches: limits.max_relaunches,
        });
    }
    let crashed = running
        .take()
        .ok_or(ExternalInteractiveError::StateUnavailable)?;
    if let Err(cleanup) =
        cleanup_resources_after_observed_browser_exit(Some(crashed.cdp), crashed.process).await
    {
        return Err(ExternalInteractiveError::RecoveryCleanup {
            cleanup: Box::new(cleanup),
        });
    }
    if cancellation.is_cancelled() {
        return Err(ExternalInteractiveError::Cancelled);
    }
    let rebuilt = open_running_engine(state, limits, cancellation, false).await?;
    state.invalidate_image();
    let control = TerminalTransactionControl::new(cancellation, clock, None);
    if let Err(operation) = state.frame.reset_controlled(&control) {
        return Err(finish_startup_failure(operation, Some(rebuilt.cdp), rebuilt.process).await);
    }
    *running = Some(rebuilt);
    increment(relaunches)?;
    Ok(true)
}

async fn finish_startup_failure(
    operation: ExternalInteractiveError,
    cdp: Option<CdpSession>,
    process: ExternalEngineProcess,
) -> ExternalInteractiveError {
    match cleanup_resources(cdp, process).await {
        Ok(()) => operation,
        Err(cleanup) => ExternalInteractiveError::OperationAndCleanup {
            operation: Box::new(operation),
            cleanup: Box::new(cleanup),
        },
    }
}

async fn cleanup_resources(
    cdp: Option<CdpSession>,
    process: ExternalEngineProcess,
) -> Result<(), ExternalInteractiveCleanupError> {
    cleanup_resources_with_close_policy(cdp, process, false).await
}

async fn cleanup_resources_after_observed_browser_exit(
    cdp: Option<CdpSession>,
    process: ExternalEngineProcess,
) -> Result<(), ExternalInteractiveCleanupError> {
    cleanup_resources_with_close_policy(cdp, process, true).await
}

async fn cleanup_resources_with_close_policy(
    cdp: Option<CdpSession>,
    process: ExternalEngineProcess,
    tolerate_terminal_cdp_close: bool,
) -> Result<(), ExternalInteractiveCleanupError> {
    let cdp_error = match cdp {
        Some(mut cdp) => match cdp.close().await {
            Ok(()) => None,
            Err(error)
                if tolerate_terminal_cdp_close && is_expected_post_exit_cdp_close_error(&error) =>
            {
                None
            }
            Err(error) => Some(error),
        },
        None => None,
    };
    let browser_error = shutdown_process(process).await.err();
    match (cdp_error, browser_error) {
        (None, None) => Ok(()),
        (Some(cdp), None) => Err(ExternalInteractiveCleanupError::CdpClose(cdp)),
        (None, Some(browser)) => Err(browser),
        (Some(cdp), Some(browser)) => Err(ExternalInteractiveCleanupError::CdpAndBrowserShutdown {
            cdp,
            browser: Box::new(browser),
        }),
    }
}

fn is_expected_post_exit_cdp_close_error(error: &CdpError) -> bool {
    matches!(error, CdpError::Closed | CdpError::WebSocket(_))
}

async fn launch_process(
    options: ExternalEngineLaunchOptions,
    cancellation: Cancellation,
) -> Result<ExternalEngineProcess, ExternalInteractiveError> {
    let result =
        tokio::task::spawn_blocking(move || launch_external_engine(&options, &cancellation))
            .await
            .map_err(|error| ExternalInteractiveError::BlockingTask {
                message: error.to_string(),
            })?;
    result.map_err(ExternalInteractiveError::Engine)
}

async fn shutdown_process(
    process: ExternalEngineProcess,
) -> Result<(), ExternalInteractiveCleanupError> {
    let profile_dir = process.isolated_profile_dir().to_path_buf();
    let (shutdown, profile_dir, removed) = tokio::task::spawn_blocking(move || {
        let mut process = process;
        let shutdown = process.shutdown();
        drop(process);
        let removed = !profile_dir.exists();
        (shutdown, profile_dir, removed)
    })
    .await
    .map_err(
        |error| ExternalInteractiveCleanupError::BrowserShutdownTask {
            message: error.to_string(),
        },
    )?;
    match shutdown {
        Err(error) => Err(ExternalInteractiveCleanupError::BrowserShutdown(error)),
        Ok(()) if !removed => {
            Err(ExternalInteractiveCleanupError::ProfileNotRemoved { profile_dir })
        }
        Ok(()) => Ok(()),
    }
}

fn launch_options(
    policies: &ExternalEnginePolicies,
) -> Result<ExternalEngineLaunchOptions, ExternalInteractiveError> {
    let mut options = ExternalEngineLaunchOptions::new(Url::parse(ABOUT_BLANK)?);
    options.executable_override = policies.executable_override.clone();
    options.user_agent = policies.user_agent.clone();
    options.javascript = if policies.disable_javascript {
        ExternalEngineJavaScriptPolicy::Disabled
    } else {
        ExternalEngineJavaScriptPolicy::Enabled
    };
    options.images = if policies.disable_images {
        ExternalEngineImagePolicy::Disabled
    } else {
        ExternalEngineImagePolicy::Enabled
    };
    options.proxy = match &policies.proxy {
        Some(proxy) => {
            let mut proxy = ExternalEngineProxy::new(Url::parse(proxy)?)?;
            if !policies.proxy_bypass.is_empty() {
                proxy = proxy.with_bypass(ExternalEngineProxyBypass::new(
                    policies.proxy_bypass.iter().map(String::as_str),
                )?);
            }
            Some(proxy)
        }
        None if policies.proxy_bypass.is_empty() => None,
        None => return Err(ExternalInteractiveError::ProxyBypassWithoutProxy),
    };
    Ok(options)
}

fn input_adapter(
    columns: u16,
    rows: u16,
    viewport: ExternalEngineViewport,
) -> Result<ExternalInputAdapter, ExternalInteractiveError> {
    let geometry = ExternalInputGeometry::new(
        columns,
        page_rows(rows),
        f64::from(viewport.width()),
        f64::from(viewport.height()),
    )?;
    ExternalInputAdapter::new(geometry).map_err(ExternalInteractiveError::Input)
}

const fn projection_samples(backend: Backend) -> (u32, u32) {
    match backend {
        Backend::Quadrant | Backend::Braille => (2, 4),
        Backend::Auto | Backend::Text | Backend::Cells | Backend::Halfblock => (1, 2),
    }
}

fn layout_dimension(cells: u16, samples: u32, density: LayoutDensity) -> u32 {
    let (numerator, denominator) = density.ratio();
    u32::from(cells)
        .saturating_mul(samples)
        .saturating_mul(numerator)
        .div_ceil(denominator)
}

fn infer_layout_density(
    viewport: ExternalEngineViewport,
    columns: u16,
    rows: u16,
    horizontal_samples: u32,
    vertical_samples: u32,
) -> Option<LayoutDensity> {
    [
        LayoutDensity::Readable,
        LayoutDensity::Balanced,
        LayoutDensity::Overview,
    ]
    .into_iter()
    .find(|density| {
        viewport.width() == layout_dimension(columns, horizontal_samples, *density)
            && viewport.height() == layout_dimension(rows, vertical_samples, *density)
    })
}

fn scaled_viewport_dimension(
    current_dimension: u32,
    current_cells: u16,
    next_cells: u16,
) -> Result<u32, ExternalInteractiveError> {
    if current_cells == 0 || next_cells == 0 {
        return Err(ExternalInteractiveError::InvalidRequest {
            field: "resize geometry",
        });
    }
    let divisor = u64::from(current_cells);
    let numerator = u64::from(current_dimension)
        .checked_mul(u64::from(next_cells))
        .ok_or(ExternalInteractiveError::ResizeOverflow)?;
    let rounded = numerator
        .checked_add(divisor / 2)
        .ok_or(ExternalInteractiveError::ResizeOverflow)?;
    let scaled = rounded / divisor;
    u32::try_from(scaled).map_err(|_| ExternalInteractiveError::ResizeOverflow)
}

fn report(
    reason: ExternalInteractiveExitReason,
    events_processed: usize,
    frames_written: usize,
    relaunches: usize,
) -> ExternalInteractiveReport {
    ExternalInteractiveReport {
        reason,
        events_processed,
        frames_written,
        relaunches,
    }
}

fn increment(value: &mut usize) -> Result<(), ExternalInteractiveError> {
    *value = value
        .checked_add(1)
        .ok_or(ExternalInteractiveError::CounterExhausted)?;
    Ok(())
}

fn preserve_operation_cleanup<T>(
    operation: Result<T, ExternalInteractiveError>,
    cleanup: Result<(), ExternalInteractiveCleanupError>,
) -> Result<T, ExternalInteractiveError> {
    match (operation, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(cleanup)) => Err(ExternalInteractiveError::Cleanup(cleanup)),
        (Err(operation), Ok(())) => Err(operation),
        (Err(operation), Err(cleanup)) => Err(ExternalInteractiveError::OperationAndCleanup {
            operation: Box::new(operation),
            cleanup: Box::new(cleanup),
        }),
    }
}

fn preserve_terminal_restore<T>(
    operation: Result<T, ExternalInteractiveError>,
    restore: Result<(), PlatformError>,
) -> Result<T, ExternalInteractiveError> {
    match (operation, restore) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(restore)) => Err(ExternalInteractiveError::TerminalRestore(restore)),
        (Err(operation), Ok(())) => Err(operation),
        (Err(operation), Err(restore)) => Err(ExternalInteractiveError::OperationAndRestore {
            operation: Box::new(operation),
            restore,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use tg_browser::ExternalEngineViewport;
    use tg_network::{CdpError, CdpProtocolError};

    use super::{
        LayoutDensity, infer_layout_density, is_expected_post_exit_cdp_close_error,
        layout_dimension,
    };

    #[test]
    fn layout_density_moves_between_readable_balanced_and_overview_widths()
    -> Result<(), Box<dyn Error>> {
        assert_eq!(layout_dimension(251, 1, LayoutDensity::Readable), 251);
        assert_eq!(layout_dimension(251, 1, LayoutDensity::Balanced), 377);
        assert_eq!(layout_dimension(251, 1, LayoutDensity::Overview), 502);
        assert_eq!(
            LayoutDensity::Balanced.zoom_in(),
            Some(LayoutDensity::Readable)
        );
        assert_eq!(
            LayoutDensity::Balanced.zoom_out(),
            Some(LayoutDensity::Overview)
        );
        let viewport = ExternalEngineViewport::new(377, 225)?;
        assert_eq!(
            infer_layout_density(viewport, 251, 75, 1, 2),
            Some(LayoutDensity::Balanced)
        );
        Ok(())
    }

    #[test]
    fn observed_browser_exit_tolerates_only_terminal_cdp_close_errors() {
        assert!(is_expected_post_exit_cdp_close_error(&CdpError::Closed));
        assert!(is_expected_post_exit_cdp_close_error(&CdpError::WebSocket(
            "connection reset".to_owned()
        )));
        assert!(!is_expected_post_exit_cdp_close_error(&CdpError::Timeout));
        assert!(!is_expected_post_exit_cdp_close_error(
            &CdpError::MalformedMessage
        ));
        assert!(!is_expected_post_exit_cdp_close_error(&CdpError::Protocol(
            Box::new(CdpProtocolError {
                request_id: 1,
                session_id: None,
                code: -32_000,
                message: "unexpected protocol failure".to_owned(),
                data: None,
            })
        )));
    }
}
