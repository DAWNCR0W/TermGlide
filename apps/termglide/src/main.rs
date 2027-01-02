use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::Mutex;

use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;
use termglide::graphics::{GraphicsProtocol, PixelSize};
use termglide::{external, external_interactive};
use tg_config::{Config, ConfigError};
use tg_core::{Cancellation, ErrorKind, ResourceLimits};
use tg_platform::{PlatformError, default_config_path, install_panic_restore_hook};
use tg_terminal::{Backend, ColorLevel, TerminalCapabilities};
use tg_url::{BrowserUrl, UrlError, resolve_address};
use thiserror::Error;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Debug, Parser)]
#[command(
    name = "termglide",
    version,
    about = "A graphical web browser for the terminal.",
    long_about = None
)]
struct Cli {
    /// Path to Chrome or Chromium (overrides an absolute TERMGLIDE_BROWSER path)
    #[arg(global = true, long)]
    browser_executable: Option<PathBuf>,
    /// Terminal graphics mode (hybrid uses quadrant cells for snapshots and pipes)
    #[arg(global = true, long, value_enum, default_value = "auto")]
    renderer: RendererChoice,
    /// Language of terminal controls. The page and exported text are unchanged
    #[arg(long, env = "TERMGLIDE_UI_LANGUAGE", value_enum, default_value = "en")]
    ui_language: termglide::UiLanguage,
    /// Terminal color depth
    #[arg(global = true, long, value_enum, default_value = "auto")]
    color: ColorChoice,
    /// Browser viewport in pixels (WIDTHxHEIGHT)
    #[arg(global = true, long)]
    viewport: Option<ViewportArgument>,
    /// Browser device scale factor
    #[arg(global = true, long)]
    scale: Option<f32>,
    /// Path to a TOML configuration file
    #[arg(global = true, long)]
    config: Option<PathBuf>,
    /// Proxy server URL
    #[arg(global = true, long)]
    proxy: Option<String>,
    /// Comma-separated hosts that bypass the proxy
    #[arg(global = true, long, value_delimiter = ',')]
    no_proxy: Vec<String>,
    /// Override the browser user agent
    #[arg(global = true, long)]
    user_agent: Option<String>,
    /// Skip loading images
    #[arg(global = true, long)]
    disable_images: bool,
    /// Disable page scripts
    #[arg(global = true, long)]
    disable_javascript: bool,
    /// Limit output size in bytes (e.g. 512KiB or 2MiB)
    #[arg(global = true, long)]
    data_limit: Option<ByteSize>,
    /// Wait for a visible element after loading (noninteractive output)
    #[arg(global = true, long, value_name = "CSS")]
    wait_for: Option<String>,
    /// Selector wait budget in milliseconds (default 10000)
    #[arg(global=true,long,value_name="MS",value_parser=clap::value_parser!(u64).range(1..=120000))]
    wait_timeout_ms: Option<u64>,
    /// Write diagnostic logs to a file
    #[arg(global = true, long)]
    trace: Option<PathBuf>,
    /// Minimum severity for diagnostic logs
    #[arg(global = true, long, value_enum, default_value = "warn")]
    log_level: LogLevel,
    #[command(subcommand)]
    command: Option<Command>,
    /// Open a URL or search for a phrase
    url_or_query: Option<String>,
    /// Open the built-in offline demo
    #[arg(long, conflicts_with = "url_or_query")]
    demo: bool,
    /// Start in the text reader, or emit plain text when piped
    #[arg(long)]
    reader: bool,
    /// Pause page tasks in background tabs until you return (interactive only)
    #[arg(long)]
    freeze_background: bool,
    /// Limit automatic animation redraws to 1–120 frames per second (interactive only)
    #[arg(long, value_name = "FPS", value_parser = clap::value_parser!(u16).range(1..=120))]
    max_fps: Option<u16>,
    /// Open an additional tab (repeat up to 15 times, interactive only)
    #[arg(long, value_name = "URL_OR_QUERY")]
    tab: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show the target URL, loaded page and browser metadata as JSON
    Inspect {
        /// URL or search phrase
        url_or_query: String,
    },
    /// Save a terminal view or a browser PNG to a file
    Snapshot {
        /// Snapshot format
        #[arg(long, value_enum, default_value = "cells")]
        format: SnapshotFormat,
        /// Include the full scrollable document (PNG only)
        #[arg(long)]
        full_page: bool,
        /// Destination file
        #[arg(long)]
        output: PathBuf,
        /// URL or search phrase
        url_or_query: String,
    },
    /// Print page content to standard output
    Dump {
        /// Output format
        #[arg(long, value_enum, default_value = "dom")]
        format: DumpFormat,
        /// Extract the first visible matching element (DOM, text, Markdown or links)
        #[arg(long, value_name = "CSS")]
        select: Option<String>,
        /// URL or search phrase
        url_or_query: String,
    },
    /// Check browser availability and terminal settings
    Doctor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RendererChoice {
    Auto,
    Cells,
    Halfblock,
    Quadrant,
    Braille,
    Kitty,
    Sixel,
    Hybrid,
}

impl From<RendererChoice> for Backend {
    fn from(value: RendererChoice) -> Self {
        match value {
            RendererChoice::Auto => Self::Auto,
            RendererChoice::Cells => Self::Cells,
            RendererChoice::Halfblock => Self::Halfblock,
            RendererChoice::Quadrant
            | RendererChoice::Kitty
            | RendererChoice::Sixel
            | RendererChoice::Hybrid => Self::Quadrant,
            RendererChoice::Braille => Self::Braille,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ColorChoice {
    Auto,
    Truecolor,
    #[value(name = "256")]
    Ansi256,
    #[value(name = "16")]
    Ansi16,
    Mono,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl fmt::Display for LogLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        })
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SnapshotFormat {
    /// Plain text of the terminal cells
    Cells,
    /// Terminal graphics with ANSI styling
    Ansi,
    /// Original browser PNG (default viewport 1280x800)
    Png,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DumpFormat {
    /// HTML after the page loads
    Dom,
    /// Visible page text without markup
    Text,
    /// Rendered headings, paragraphs, lists, links, code and tables
    Markdown,
    /// Visible HTTP(S) links as JSON in document order
    Links,
    /// Plain text of the terminal cells
    Cells,
    /// Accessibility tree as JSON
    Accessibility,
}

#[derive(Debug, Clone, Copy)]
struct ViewportArgument {
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Copy)]
struct ExternalViewportPlan {
    viewport: ViewportArgument,
    device_scale: f64,
}

impl FromStr for ViewportArgument {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (width, height) = value
            .split_once(['x', 'X'])
            .ok_or_else(|| "viewport must use WIDTHxHEIGHT".to_owned())?;
        let width = width
            .parse::<u32>()
            .map_err(|_| "viewport width must be an integer".to_owned())?;
        let height = height
            .parse::<u32>()
            .map_err(|_| "viewport height must be an integer".to_owned())?;
        if width == 0 || height == 0 || width > 32_768 || height > 32_768 {
            return Err("viewport dimensions must be between 1 and 32768".to_owned());
        }
        Ok(Self { width, height })
    }
}

#[derive(Debug, Clone, Copy)]
struct ByteSize(u64);

impl FromStr for ByteSize {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let normalized = value.trim().to_ascii_lowercase();
        let (number, multiplier) = [
            ("gib", 1024_u64.pow(3)),
            ("gb", 1000_u64.pow(3)),
            ("mib", 1024_u64.pow(2)),
            ("mb", 1000_u64.pow(2)),
            ("kib", 1024_u64),
            ("kb", 1000_u64),
            ("b", 1_u64),
        ]
        .into_iter()
        .find_map(|(suffix, multiplier)| {
            normalized
                .strip_suffix(suffix)
                .map(|number| (number, multiplier))
        })
        .unwrap_or((normalized.as_str(), 1));
        let number = number.trim().parse::<u64>().map_err(|_| {
            "data limit must be an integer with an optional KiB/MiB/GiB suffix".to_owned()
        })?;
        number
            .checked_mul(multiplier)
            .map(Self)
            .ok_or_else(|| "data limit overflows u64".to_owned())
    }
}

#[derive(Debug, Error)]
enum AppError {
    #[error("interrupted")]
    Interrupted(tg_platform::ShutdownReason),
    #[error("configuration failed: {0}")]
    Config(#[from] ConfigError),
    #[error("platform initialization failed: {0}")]
    Platform(#[from] PlatformError),
    #[error("external Chrome operation failed: {0}")]
    External(#[from] external::ExternalError),
    #[error("external Chrome interactive session failed: {0}")]
    ExternalInteractive(#[from] external_interactive::ExternalInteractiveError),
    #[error("URL operation failed: {0}")]
    Url(#[from] UrlError),
    #[error("I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("JSON serialization failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("logging initialization failed: {0}")]
    Logging(String),
    #[error("requested viewport scale must be finite and positive")]
    InvalidScale,
    #[error("data limit cannot be represented by this platform")]
    DataLimit,
    #[error("--tab requires an interactive terminal")]
    TabsRequireTerminal,
    #[error("--freeze-background requires an interactive terminal")]
    FreezeRequiresTerminal,
    #[error("--max-fps requires an interactive terminal")]
    FpsRequiresTerminal,
    #[error("--demo opens a page and cannot be combined with a subcommand")]
    DemoWithCommand,
    #[error("--wait-for requires a noninteractive page output")]
    WaitNeedsOutput,
    #[error("--select supports DOM, text, Markdown and links")]
    UnsupportedScope,
    #[error("--wait-timeout-ms requires --wait-for or --select")]
    MissingSelector,
    #[error("--full-page requires snapshot --format png")]
    FullPageRequiresPng,
    #[error("serialized output exceeds the limit of {maximum} bytes")]
    OutputLimit { maximum: usize },
    #[error("at most 15 additional tabs are supported")]
    TabLimit,
}

impl AppError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Interrupted(tg_platform::ShutdownReason::Interrupt) => 130,
            Self::Interrupted(tg_platform::ShutdownReason::Terminate) => 143,
            Self::Interrupted(tg_platform::ShutdownReason::Hangup) => 129,
            Self::Config(_)
            | Self::InvalidScale
            | Self::DataLimit
            | Self::FreezeRequiresTerminal
            | Self::FpsRequiresTerminal
            | Self::DemoWithCommand
            | Self::WaitNeedsOutput
            | Self::UnsupportedScope
            | Self::MissingSelector
            | Self::FullPageRequiresPng
            | Self::OutputLimit { .. }
            | Self::TabsRequireTerminal
            | Self::TabLimit => 2,
            Self::Platform(_) => 40,
            Self::External(
                external::ExternalError::UnsupportedOutput { .. }
                | external::ExternalError::ProxyBypassWithoutProxy
                | external::ExternalError::TargetCredentialsDisallowed
                | external::ExternalError::InvalidDeviceScale
                | external::ExternalError::InvalidTerminalGeometry
                | external::ExternalError::InvalidRenderLimits
                | external::ExternalError::InvalidSelector
                | external::ExternalError::InvalidWaitTimeout
                | external::ExternalError::SnapshotDimensions
                | external::ExternalError::SnapshotQuota { .. }
                | external::ExternalError::DomOutputLimit { .. }
                | external::ExternalError::MarkdownLimit { .. }
                | external::ExternalError::TextOutputLimit { .. },
            ) => 2,
            Self::External(external::ExternalError::SelectorTimeout { .. }) => {
                ErrorKind::NavigationLimit.automation_exit_code()
            }
            Self::External(_) => ErrorKind::Internal.automation_exit_code(),
            Self::ExternalInteractive(
                external_interactive::ExternalInteractiveError::InvalidLimits
                | external_interactive::ExternalInteractiveError::InvalidRequest { .. }
                | external_interactive::ExternalInteractiveError::TargetCredentialsDisallowed
                | external_interactive::ExternalInteractiveError::ProxyBypassWithoutProxy
                | external_interactive::ExternalInteractiveError::UnsupportedBackend { .. },
            ) => 2,
            Self::ExternalInteractive(
                external_interactive::ExternalInteractiveError::Platform(_),
            ) => 40,
            Self::ExternalInteractive(external_interactive::ExternalInteractiveError::Url(_)) => 10,
            Self::ExternalInteractive(_) => ErrorKind::Internal.automation_exit_code(),
            Self::Url(_) => 10,
            Self::Io(_) | Self::Json(_) | Self::Logging(_) => {
                ErrorKind::Internal.automation_exit_code()
            }
        }
    }
}

#[derive(Debug)]
struct RuntimeOptions {
    config: Config,
    config_path: PathBuf,
    capabilities: TerminalCapabilities,
    backend: Backend,
    graphics: Option<GraphicsProtocol>,
    hybrid: bool,
    columns: u16,
    rows: u16,
    device_scale: f64,
    limits: ResourceLimits,
}

const EXTERNAL_CHROME_EXECUTION: &str = "termglide <URL>";
const EXTERNAL_CHROME_DISCOVERY_RECOVERY: &str = "Install Google Chrome or Chromium, or rerun `termglide --browser-executable /absolute/path/to/chrome doctor`.";
const EXTERNAL_CHROME_SELECTED_PATH_RECOVERY: &str = "Verify the selected Chrome/Chromium binary can launch, then rerun `termglide --browser-executable <selected-path> doctor`.";
const EXTERNAL_CHROME_OVERRIDE_RECOVERY: &str = "Verify `--browser-executable` names an executable Chrome/Chromium binary, then rerun `termglide --browser-executable /absolute/path/to/chrome doctor`.";

#[derive(Debug, Serialize)]
struct ExternalChromeDoctor {
    status: &'static str,
    requested_executable: Option<String>,
    selected_executable: Option<String>,
    browser_version: Option<external::ExternalBrowserMetadata>,
    execution: &'static str,
    recovery: &'static str,
    error: Option<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    install_panic_restore_hook();
    let cli = Cli::parse();
    if let Err(error) = initialize_logging(cli.log_level, cli.trace.as_deref()) {
        eprintln!("termglide: {error}");
        return ExitCode::from(error.exit_code());
    }
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("termglide: {error}");
            ExitCode::from(error.exit_code())
        }
    }
}

fn selected_element(cli: &Cli) -> Option<&str> {
    match &cli.command {
        Some(Command::Dump { select, .. }) => select.as_deref(),
        _ => None,
    }
}

async fn run(cli: Cli) -> Result<(), AppError> {
    if matches!(
        cli.command,
        Some(Command::Dump {
            format: DumpFormat::Accessibility | DumpFormat::Cells,
            select: Some(_),
            ..
        })
    ) {
        return Err(AppError::UnsupportedScope);
    }
    if matches!(
        cli.command,
        Some(Command::Snapshot {
            full_page: true,
            format: SnapshotFormat::Cells | SnapshotFormat::Ansi,
            ..
        })
    ) {
        return Err(AppError::FullPageRequiresPng);
    }
    if cli.wait_timeout_ms.is_some() && cli.wait_for.is_none() && selected_element(&cli).is_none() {
        return Err(AppError::MissingSelector);
    }
    if cli.wait_for.is_some()
        && (is_interactive_request(&cli) || matches!(cli.command, Some(Command::Doctor)))
    {
        return Err(AppError::WaitNeedsOutput);
    }
    if cli.demo && cli.command.is_some() {
        return Err(AppError::DemoWithCommand);
    }
    if !cli.tab.is_empty() && !is_interactive_request(&cli) {
        return Err(AppError::TabsRequireTerminal);
    }
    if cli.freeze_background && !is_interactive_request(&cli) {
        return Err(AppError::FreezeRequiresTerminal);
    }
    if cli.max_fps.is_some() && !is_interactive_request(&cli) {
        return Err(AppError::FpsRequiresTerminal);
    }
    let runtime = runtime_options(&cli)?;
    let cancellation = Cancellation::new();
    if is_interactive_request(&cli) {
        return run_interactive(&cli, &runtime, &cancellation).await;
    }

    // Give the signal race a single stable pointer rather than nesting the
    // terminal event loop and all automation futures in the dispatcher.
    let mut operation = Box::pin(run_scripted(&cli, &runtime, &cancellation));
    tokio::select! {
        biased;
        signal=tg_platform::shutdown_signal()=>{
            let Ok(reason)=signal else {return operation.await};
            cancellation.cancel();
            match operation.await {
                Ok(())|Err(AppError::External(external::ExternalError::Cancelled |
                    external::ExternalError::Engine(tg_browser::ExternalEngineError::Cancelled))) => Err(AppError::Interrupted(reason)),
                Err(e)=>Err(e),
            }
        }
        result=&mut operation=>result,
    }
}

async fn run_interactive(
    cli: &Cli,
    runtime: &RuntimeOptions,
    cancellation: &Cancellation,
) -> Result<(), AppError> {
    let target = command_target(cli, &runtime.config)?;
    let initial_tabs = additional_tabs(&cli.tab, &runtime.config)?;
    let request = external_request(cli, runtime, &target, runtime.graphics, true);
    Box::pin(external_interactive::run_terminal_with_options(
        request,
        cancellation,
        external_interactive::ExternalInteractiveLimits::default(),
        external_interactive::InteractiveOptions {
            search_template: runtime.config.browser.default_search.clone(),
            reader: cli.reader,
            graphics: runtime.graphics,
            hybrid: runtime.hybrid,
            custom_viewport: cli.viewport.is_some(),
            initial_tabs,
            freeze_background: cli.freeze_background,
            max_fps: cli.max_fps,
            language: cli.ui_language,
        },
    ))
    .await?;
    Ok(())
}

async fn run_scripted(
    cli: &Cli,
    runtime: &RuntimeOptions,
    cancellation: &Cancellation,
) -> Result<(), AppError> {
    if matches!(cli.command, Some(Command::Doctor)) {
        return print_doctor(cli, runtime, cancellation).await;
    }
    let target = command_target(cli, &runtime.config)?;
    let output = external_output_kind(cli);
    let graphics = match output {
        external::ExternalOutputKind::SnapshotAnsi | external::ExternalOutputKind::RenderOnce => {
            runtime.graphics
        }
        _ => None,
    };
    let request = external_request(cli, runtime, &target, graphics, false);
    let scope = selected_element(cli);
    let wait = cli
        .wait_for
        .as_deref()
        .or(scope)
        .map(|selector| external::SelectorWait {
            selector: selector.to_owned(),
            scope: scope.map(str::to_owned),
            timeout: std::time::Duration::from_millis(cli.wait_timeout_ms.unwrap_or(10_000)),
        });
    let page = Box::pin(external::render_when_ready(
        request,
        graphics.map_or(output, external::ExternalOutputKind::Graphics),
        wait.as_ref(),
        cancellation,
    ))
    .await?;
    if cancellation.is_cancelled() {
        return Ok(());
    }
    dispatch_external_output(cli, &page, runtime.limits.max_bytes)
}

fn is_interactive_request(cli: &Cli) -> bool {
    should_enter_interactive(
        cli.command.is_some(),
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
    )
}

const fn should_enter_interactive(
    command_present: bool,
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
) -> bool {
    !command_present && stdin_is_terminal && stdout_is_terminal
}

fn runtime_options(cli: &Cli) -> Result<RuntimeOptions, AppError> {
    let config_path = cli.config.clone().unwrap_or(default_config_path()?);
    let mut config = if cli.config.is_some() || config_path.exists() {
        Config::load(&config_path)?
    } else {
        Config::default()
    };
    if let Some(proxy) = &cli.proxy {
        config.network.proxy = proxy.clone();
    }
    if !cli.no_proxy.is_empty() {
        config.network.no_proxy = cli.no_proxy.clone();
    }
    config.validate()?;

    let environment: HashMap<String, String> = std::env::vars().collect();
    let mut capabilities = TerminalCapabilities::from_environment(&environment);
    apply_color_choice(&mut capabilities, cli.color);
    let requested = if matches!(cli.renderer, RendererChoice::Auto) {
        RendererChoice::from_str(&config.render.backend, false)
            .map_err(|error| AppError::Config(ConfigError::Validation(error)))?
    } else {
        cli.renderer
    };
    let detect = is_interactive_request(cli)
        || (matches!(cli.command, Some(Command::Doctor)) && io::stdout().is_terminal());
    let graphics = select_graphics(requested, &capabilities, &environment, detect);
    let hybrid = detect
        && graphics.is_none()
        && config.javascript.enabled
        && !cli.disable_javascript
        && select_hybrid(
            requested,
            &capabilities,
            &environment,
            cli.viewport.is_some(),
        );
    let backend = if hybrid {
        Backend::Quadrant
    } else {
        select_renderer(requested.into(), &capabilities, &environment)
    };
    let (columns, rows) = crossterm::terminal::size().unwrap_or((120, 40));
    let scale = cli.scale.unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return Err(AppError::InvalidScale);
    }
    let mut limits = ResourceLimits::BROWSER_DEFAULT;
    let configured_limit = cli.data_limit.map(|value| value.0).or_else(|| {
        (config.network.data_limit_bytes > 0).then_some(config.network.data_limit_bytes)
    });
    if let Some(limit) = configured_limit {
        limits.max_bytes = usize::try_from(limit).map_err(|_| AppError::DataLimit)?;
    }
    Ok(RuntimeOptions {
        config,
        config_path,
        capabilities,
        backend,
        graphics,
        hybrid,
        columns: columns.max(1),
        rows: rows.max(1),
        device_scale: f64::from(scale),
        limits,
    })
}

fn apply_color_choice(capabilities: &mut TerminalCapabilities, choice: ColorChoice) {
    capabilities.color = match choice {
        ColorChoice::Auto => return,
        ColorChoice::Truecolor => ColorLevel::TrueColor,
        ColorChoice::Ansi256 => ColorLevel::Ansi256,
        ColorChoice::Ansi16 => ColorLevel::Ansi16,
        ColorChoice::Mono => ColorLevel::Monochrome,
    };
}

fn select_renderer(
    requested: Backend,
    capabilities: &TerminalCapabilities,
    environment: &HashMap<String, String>,
) -> Backend {
    if should_prefer_quadrant(requested, capabilities, environment) {
        return Backend::Quadrant;
    }
    if !matches!(requested, Backend::Auto) {
        return requested;
    }
    if capabilities.supports_backend(Backend::Halfblock) {
        Backend::Halfblock
    } else if capabilities.supports_backend(Backend::Cells) {
        Backend::Cells
    } else {
        Backend::Text
    }
}

fn should_prefer_quadrant(
    requested: Backend,
    capabilities: &TerminalCapabilities,
    environment: &HashMap<String, String>,
) -> bool {
    matches!(requested, Backend::Auto)
        && capabilities.supports_backend(Backend::Quadrant)
        && (matches!(
            capabilities.color,
            ColorLevel::TrueColor | ColorLevel::Ansi256
        ) || environment
            .get("TERM_PROGRAM")
            .is_some_and(|program| program.eq_ignore_ascii_case("Apple_Terminal")))
}

fn select_graphics(
    renderer: RendererChoice,
    capabilities: &TerminalCapabilities,
    environment: &HashMap<String, String>,
    detect: bool,
) -> Option<GraphicsProtocol> {
    match renderer {
        RendererChoice::Kitty => Some(GraphicsProtocol::Kitty),
        RendererChoice::Sixel => Some(GraphicsProtocol::Sixel),
        RendererChoice::Auto
            if detect
                && !capabilities.dumb
                && capabilities.color != ColorLevel::Monochrome
                && !environment.contains_key("NO_COLOR") =>
        {
            GraphicsProtocol::detect(environment)
        }
        _ => None,
    }
}

fn select_hybrid(
    renderer: RendererChoice,
    capabilities: &TerminalCapabilities,
    environment: &HashMap<String, String>,
    custom_viewport: bool,
) -> bool {
    // Glyphs are independent of the color depth. The terminal encoder
    // reduces the entire composed frame, including text, to the chosen palette.
    if !capabilities.supports_backend(Backend::Quadrant) {
        return false;
    }
    match renderer {
        RendererChoice::Hybrid => true,
        RendererChoice::Auto => {
            !custom_viewport
                && !environment.contains_key("TMUX")
                && !environment.contains_key("STY")
                && !environment
                    .get("TERM")
                    .is_some_and(|term| term.starts_with("screen") || term.starts_with("tmux"))
        }
        _ => false,
    }
}

fn additional_tabs(inputs: &[String], config: &Config) -> Result<Vec<String>, AppError> {
    if inputs.len() > 15 {
        return Err(AppError::TabLimit);
    }
    inputs
        .iter()
        .map(|input| {
            let url = resolve_address(input, &config.browser.default_search)?;
            let parsed =
                url::Url::parse(url.serialized()).map_err(external::ExternalError::from)?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(external::ExternalError::TargetCredentialsDisallowed.into());
            }
            Ok(url.serialized().to_owned())
        })
        .collect()
}

fn command_target(cli: &Cli, config: &Config) -> Result<BrowserUrl, AppError> {
    if cli.demo {
        return Ok(BrowserUrl::parse(&termglide::demo_url())?);
    }
    let input = match &cli.command {
        Some(Command::Inspect { url_or_query })
        | Some(Command::Snapshot { url_or_query, .. })
        | Some(Command::Dump { url_or_query, .. }) => url_or_query.as_str(),
        Some(Command::Doctor) => config.browser.homepage.as_str(),
        None => cli
            .url_or_query
            .as_deref()
            .unwrap_or(config.browser.homepage.as_str()),
    };
    Ok(resolve_address(input, &config.browser.default_search)?)
}

fn external_request(
    cli: &Cli,
    runtime: &RuntimeOptions,
    target: &BrowserUrl,
    graphics: Option<GraphicsProtocol>,
    interactive: bool,
) -> external::ExternalRenderRequest {
    let viewport = cli.viewport.map_or_else(
        || {
            // Document extraction should see a normal desktop layout, not the
            // much smaller cell sampling grid used by a one-shot terminal render.
            if !interactive
                && matches!(
                    external_output_kind(cli),
                    external::ExternalOutputKind::Inspect
                        | external::ExternalOutputKind::SnapshotPng { .. }
                        | external::ExternalOutputKind::DumpText
                        | external::ExternalOutputKind::DumpLinks
                        | external::ExternalOutputKind::DumpMarkdown
                        | external::ExternalOutputKind::DumpDom
                        | external::ExternalOutputKind::DumpAccessibility
                )
            {
                return ExternalViewportPlan {
                    viewport: ViewportArgument {
                        width: 1280,
                        height: 800,
                    },
                    device_scale: runtime.device_scale,
                };
            }
            if interactive && runtime.hybrid {
                return ExternalViewportPlan {
                    viewport: ViewportArgument {
                        width: u32::from(runtime.columns) * 7,
                        height: u32::from(runtime.rows.saturating_sub(1).max(1)) * 15,
                    },
                    device_scale: runtime.device_scale,
                };
            }
            if graphics.is_some() {
                let rows = if interactive {
                    runtime.rows.saturating_sub(1).max(1)
                } else {
                    runtime.rows
                };
                let pixels = PixelSize::terminal(runtime.columns, rows);
                return ExternalViewportPlan {
                    viewport: ViewportArgument {
                        width: pixels.width,
                        height: pixels.height,
                    },
                    device_scale: runtime.device_scale,
                };
            }
            external_default_viewport(
                runtime.backend,
                runtime.columns,
                runtime.rows,
                runtime.device_scale,
            )
        },
        |viewport| ExternalViewportPlan {
            viewport,
            device_scale: runtime.device_scale,
        },
    );
    external::ExternalRenderRequest {
        target: target.serialized().to_owned(),
        policies: external::ExternalEnginePolicies {
            executable_override: cli.browser_executable.clone(),
            proxy: (!runtime.config.network.proxy.trim().is_empty())
                .then(|| runtime.config.network.proxy.clone()),
            proxy_bypass: runtime.config.network.no_proxy.clone(),
            user_agent: cli.user_agent.clone(),
            disable_images: cli.disable_images,
            disable_javascript: cli.disable_javascript || !runtime.config.javascript.enabled,
        },
        viewport: external::ExternalViewport {
            width: viewport.viewport.width,
            height: viewport.viewport.height,
            device_scale: viewport.device_scale,
        },
        terminal_columns: runtime.columns,
        terminal_rows: runtime.rows,
        backend: runtime.backend,
        capabilities: runtime.capabilities,
        limits: external::ExternalRenderLimits {
            max_bytes: runtime.limits.max_bytes,
            max_cells: runtime.limits.max_elements,
        },
    }
}

fn external_default_viewport(
    backend: Backend,
    columns: u16,
    rows: u16,
    requested_device_scale: f64,
) -> ExternalViewportPlan {
    let (horizontal_samples, vertical_samples, scale_numerator, scale_denominator) = match backend {
        Backend::Quadrant => (2, 4, 3, 2),
        Backend::Braille => (2, 4, 1, 1),
        Backend::Auto | Backend::Text | Backend::Cells | Backend::Halfblock => (1, 2, 3, 2),
    };
    ExternalViewportPlan {
        viewport: ViewportArgument {
            width: u32::from(columns)
                .saturating_mul(horizontal_samples)
                .saturating_mul(scale_numerator)
                .div_ceil(scale_denominator)
                .clamp(1, 32_768),
            height: u32::from(rows)
                .saturating_mul(vertical_samples)
                .saturating_mul(scale_numerator)
                .div_ceil(scale_denominator)
                .clamp(1, 32_768),
        },
        device_scale: requested_device_scale,
    }
}

fn external_output_kind(cli: &Cli) -> external::ExternalOutputKind {
    match &cli.command {
        Some(Command::Inspect { .. }) => external::ExternalOutputKind::Inspect,
        Some(Command::Snapshot {
            format: SnapshotFormat::Cells,
            ..
        }) => external::ExternalOutputKind::SnapshotCells,
        Some(Command::Snapshot {
            format: SnapshotFormat::Ansi,
            ..
        }) => external::ExternalOutputKind::SnapshotAnsi,
        Some(Command::Snapshot {
            format: SnapshotFormat::Png,
            full_page,
            ..
        }) => external::ExternalOutputKind::SnapshotPng {
            full_page: *full_page,
        },
        Some(Command::Dump {
            format: DumpFormat::Cells,
            ..
        }) => external::ExternalOutputKind::DumpCells,
        Some(Command::Dump {
            format: DumpFormat::Dom,
            ..
        }) => external::ExternalOutputKind::DumpDom,
        Some(Command::Dump {
            format: DumpFormat::Text,
            ..
        }) => external::ExternalOutputKind::DumpText,
        Some(Command::Dump {
            format: DumpFormat::Markdown,
            ..
        }) => external::ExternalOutputKind::DumpMarkdown,
        Some(Command::Dump {
            format: DumpFormat::Links,
            ..
        }) => external::ExternalOutputKind::DumpLinks,
        Some(Command::Dump {
            format: DumpFormat::Accessibility,
            ..
        }) => external::ExternalOutputKind::DumpAccessibility,
        None if cli.reader => external::ExternalOutputKind::DumpText,
        Some(Command::Doctor) | None => external::ExternalOutputKind::RenderOnce,
    }
}

fn dispatch_external_output(
    cli: &Cli,
    page: &external::ExternalRenderedPage,
    maximum: usize,
) -> Result<(), AppError> {
    let write_text = || {
        let text = page
            .text
            .as_deref()
            .ok_or(external::ExternalError::MissingText)?;
        write_stdout(text.as_bytes())
    };
    match &cli.command {
        Some(Command::Inspect { .. }) => {
            #[derive(Serialize)]
            struct Inspection<'a> {
                url: &'a str,
                engine: &'static str,
                browser: &'a external::ExternalBrowserMetadata,
                page: &'a Option<external::PageMetadata>,
            }
            write_json_stdout(
                &Inspection {
                    url: &page.target,
                    engine: "chrome",
                    browser: &page.browser,
                    page: &page.page,
                },
                maximum,
            )
        }
        Some(Command::Snapshot { format, output, .. }) => match format {
            SnapshotFormat::Cells => write_atomic(output, page.cell_text()?.as_bytes()),
            SnapshotFormat::Ansi => write_atomic(output, page.ansi()?),
            SnapshotFormat::Png => write_atomic(
                output,
                page.png
                    .as_deref()
                    .ok_or(external::ExternalError::MissingPng)?,
            ),
        },
        Some(Command::Dump { format, .. }) => match format {
            DumpFormat::Cells => write_stdout(page.cell_text()?.as_bytes()),
            DumpFormat::Dom => {
                let html = page.outer_html()?;
                if io::stdout().is_terminal() {
                    write_stdout(terminal_text(html, false).as_bytes())
                } else {
                    write_stdout(html.as_bytes())
                }
            }
            DumpFormat::Text | DumpFormat::Markdown => write_text(),
            DumpFormat::Links => write_json_stdout(&page.links, maximum),
            DumpFormat::Accessibility => {
                let tree = page
                    .accessibility
                    .as_ref()
                    .ok_or(external::ExternalError::MissingAccessibilityTree)?;
                write_json_stdout(tree, maximum)
            }
        },
        Some(Command::Doctor) => Ok(()),
        None if cli.reader => write_text(),
        None => write_stdout(page.ansi()?),
    }
}

fn write_stdout(bytes: &[u8]) -> Result<(), AppError> {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_json_stdout<T: Serialize>(value: &T, maximum: usize) -> Result<(), AppError> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    let safe = if io::stdout().is_terminal() {
        terminal_text(&text, true)
    } else {
        Cow::Borrowed(text.as_str())
    };
    if safe.len() > maximum {
        return Err(AppError::OutputLimit { maximum });
    }
    write_stdout(safe.as_bytes())
}

// HTML can contain literal terminal controls. JSON escapes C0 already but can
// still contain C1 and directional controls. Retain exact values in JSON.
fn terminal_text(text: &str, json: bool) -> Cow<'_, str> {
    let control = |ch: char| {
        (ch.is_control() && !matches!(ch, '\n' | '\t'))
            || matches!(ch,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    };
    if !text.chars().any(control) {
        return Cow::Borrowed(text);
    }
    let mut safe = String::with_capacity(text.len());
    for ch in text.chars() {
        if !control(ch) {
            safe.push(ch);
        } else if json {
            safe.push_str(&format!("\\u{:04x}", u32::from(ch)));
        } else {
            safe.push(' ');
        }
    }
    Cow::Owned(safe)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let parent = path
        .parent()
        .filter(|value| !value.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("snapshot");
    // Concurrent snapshots must never share a temporary file or follow an existing symlink.
    let temporary = parent.join(format!(".{file_name}.termglide-{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&temporary)?;
    let written = file.write_all(bytes);
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, path)) {
        let _cleanup_result = std::fs::remove_file(&temporary);
        return Err(AppError::Io(error));
    }
    Ok(())
}

async fn print_doctor(
    cli: &Cli,
    runtime: &RuntimeOptions,
    cancellation: &Cancellation,
) -> Result<(), AppError> {
    #[derive(Serialize)]
    struct Doctor<'a> {
        version: &'a str,
        os: &'a str,
        architecture: &'a str,
        config_file: String,
        renderer: String,
        external_chrome: ExternalChromeDoctor,
    }
    let report = Doctor {
        version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        config_file: runtime.config_path.display().to_string(),
        renderer: match runtime.graphics {
            Some(GraphicsProtocol::Kitty) => "kitty".to_owned(),
            Some(GraphicsProtocol::Sixel) => "sixel".to_owned(),
            None if runtime.hybrid => "hybrid".to_owned(),
            None => format!("{:?}", runtime.backend).to_ascii_lowercase(),
        },
        external_chrome: doctor_external_chrome(cli.browser_executable.clone(), cancellation).await,
    };
    if cancellation.is_cancelled() {
        return Ok(());
    }
    write_json_stdout(&report, runtime.limits.max_bytes)
}

async fn doctor_external_chrome(
    executable_override: Option<PathBuf>,
    cancellation: &Cancellation,
) -> ExternalChromeDoctor {
    let requested_executable = executable_override
        .as_ref()
        .map(|path| path.display().to_string())
        .or_else(|| {
            std::env::var_os("TERMGLIDE_BROWSER")
                .filter(|p| !p.is_empty())
                .map(|p| p.to_string_lossy().into_owned())
        });
    let diagnostic = external::diagnose_controlled(executable_override, cancellation).await;
    external_chrome_doctor_report(requested_executable, diagnostic)
}

fn external_chrome_doctor_report(
    requested_executable: Option<String>,
    diagnostic: Result<external::ExternalEngineDiagnostic, external::ExternalError>,
) -> ExternalChromeDoctor {
    match diagnostic {
        Ok(external::ExternalEngineDiagnostic::Ready {
            executable,
            browser,
        }) => ExternalChromeDoctor {
            status: "ready",
            requested_executable,
            selected_executable: Some(executable.display().to_string()),
            browser_version: Some(browser),
            execution: EXTERNAL_CHROME_EXECUTION,
            recovery: EXTERNAL_CHROME_SELECTED_PATH_RECOVERY,
            error: None,
        },
        Ok(external::ExternalEngineDiagnostic::Unhealthy { executable, error }) => {
            ExternalChromeDoctor {
                status: "unhealthy",
                requested_executable,
                selected_executable: Some(executable.display().to_string()),
                browser_version: None,
                execution: EXTERNAL_CHROME_EXECUTION,
                recovery: EXTERNAL_CHROME_SELECTED_PATH_RECOVERY,
                error: Some(error.to_string()),
            }
        }
        Err(external::ExternalError::Engine(
            tg_browser::ExternalEngineError::ExecutableNotFound,
        )) => ExternalChromeDoctor {
            status: "unavailable",
            requested_executable,
            selected_executable: None,
            browser_version: None,
            execution: EXTERNAL_CHROME_EXECUTION,
            recovery: EXTERNAL_CHROME_DISCOVERY_RECOVERY,
            error: Some("could not discover a Google Chrome or Chromium executable".to_owned()),
        },
        Err(error) => {
            let recovery = if requested_executable.is_some() {
                EXTERNAL_CHROME_OVERRIDE_RECOVERY
            } else {
                EXTERNAL_CHROME_DISCOVERY_RECOVERY
            };
            ExternalChromeDoctor {
                status: "unavailable",
                requested_executable,
                selected_executable: None,
                browser_version: None,
                execution: EXTERNAL_CHROME_EXECUTION,
                recovery,
                error: Some(error.to_string()),
            }
        }
    }
}

fn initialize_logging(level: LogLevel, trace: Option<&Path>) -> Result<(), AppError> {
    let filter = EnvFilter::new(level.to_string());
    if let Some(path) = trace {
        if let Some(parent) = path.parent().filter(|value| !value.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::File::create(path)?;
        tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_ansi(false)
                    .with_writer(Mutex::new(file)),
            )
            .try_init()
            .map_err(|error| AppError::Logging(error.to_string()))
    } else {
        tracing_subscriber::registry()
            .with(filter)
            .with(tracing_subscriber::fmt::layer().with_writer(io::stderr))
            .try_init()
            .map_err(|error| AppError::Logging(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::error::Error;
    use std::path::PathBuf;
    use std::str::FromStr;

    use clap::Parser;
    use termglide::external::{
        ExternalBrowserMetadata, ExternalEngineDiagnostic, ExternalOutputKind,
    };
    use termglide::external_interactive::ExternalInteractiveError;
    use tg_browser::ExternalEngineError;
    use tg_core::ErrorKind;
    use tg_network::CdpError;
    use tg_terminal::{Backend, ColorLevel, TerminalCapabilities};

    use super::{
        AppError, ByteSize, Cli, Command, ViewportArgument, external_chrome_doctor_report,
        external_default_viewport, external_output_kind, should_enter_interactive,
        should_prefer_quadrant,
    };

    #[test]
    fn tty_documents_cannot_apply_terminal_controls_and_json_round_trips()
    -> Result<(), Box<dyn Error>> {
        let text = "한글\ttext\n\x1b[2J\u{9b}3m\u{202e}end";
        let plain = super::terminal_text(text, false);
        assert_eq!(plain, "한글\ttext\n [2J 3m end");
        let encoded = serde_json::to_string(text)?;
        let safe = super::terminal_text(&encoded, true);
        assert!(!safe.contains(['\x1b', '\u{9b}', '\u{202e}']));
        assert_eq!(serde_json::from_str::<String>(&safe)?, text);
        Ok(())
    }

    #[test]
    fn cli_contract_parses_global_and_automation_commands() -> Result<(), Box<dyn Error>> {
        let cli = Cli::try_parse_from([
            "termglide",
            "--viewport",
            "800x600",
            "dump",
            "--format",
            "dom",
            "https://example.com",
        ])?;
        assert!(matches!(cli.command, Some(Command::Dump { .. })));
        let viewport = cli.viewport.ok_or("missing viewport")?;
        assert_eq!((viewport.width, viewport.height), (800, 600));
        Ok(())
    }

    #[test]
    fn tab_arguments_resolve_before_launch() -> Result<(), Box<dyn Error>> {
        let cli = Cli::try_parse_from([
            "termglide",
            "example.com",
            "--tab",
            "localhost:3000",
            "--tab",
            "rust tools",
        ])?;
        let mut config = tg_config::Config::default();
        config.browser.default_search = "https://example.org/?s={query}".to_owned();
        assert_eq!(
            super::additional_tabs(&cli.tab, &config)?,
            [
                "http://localhost:3000/",
                "https://example.org/?s=rust+tools"
            ]
        );
        for bad in ["https://user:pass@example.com", "javascript:alert(1)", " "] {
            assert!(super::additional_tabs(&[bad.into()], &config).is_err());
        }
        assert!(matches!(
            super::additional_tabs(&vec!["example.com".to_owned(); 16], &config),
            Err(AppError::TabLimit)
        ));
        Ok(())
    }

    #[test]
    fn automatic_graphics_require_a_color_terminal() -> Result<(), Box<dyn Error>> {
        use super::{GraphicsProtocol, RendererChoice, select_graphics};
        let mut env = HashMap::from([("TERM".to_owned(), "xterm-kitty".to_owned())]);
        let caps = TerminalCapabilities::from_environment(&env);
        assert_eq!(
            select_graphics(RendererChoice::Auto, &caps, &env, true),
            Some(GraphicsProtocol::Kitty)
        );
        assert_eq!(
            select_graphics(RendererChoice::Auto, &caps, &env, false),
            None
        );
        assert_eq!(
            select_graphics(RendererChoice::Cells, &caps, &env, true),
            None
        );
        env.insert("NO_COLOR".to_owned(), String::new());
        assert_eq!(
            select_graphics(RendererChoice::Auto, &caps, &env, true),
            None
        );
        let cli = Cli::try_parse_from(["termglide", "--renderer", "sixel", "example.com"])?;
        assert_eq!(
            select_graphics(cli.renderer, &caps, &env, false),
            Some(GraphicsProtocol::Sixel)
        );
        Ok(())
    }

    #[test]
    fn hybrid_auto_preserves_custom_viewports_and_mux_sessions() {
        use super::{RendererChoice, select_hybrid};
        let mut env = HashMap::from([("TERM".to_owned(), "xterm-256color".to_owned())]);
        let caps = TerminalCapabilities::from_environment(&env);
        assert!(select_hybrid(RendererChoice::Auto, &caps, &env, false));
        assert!(!select_hybrid(RendererChoice::Auto, &caps, &env, true));
        assert!(!select_hybrid(RendererChoice::Quadrant, &caps, &env, false));
        env.insert("TMUX".to_owned(), "1".to_owned());
        assert!(!select_hybrid(RendererChoice::Auto, &caps, &env, false));
        assert!(select_hybrid(RendererChoice::Hybrid, &caps, &env, false));
    }

    #[test]
    fn hybrid_keeps_glyphs_on_low_color_terminals() {
        use super::{RendererChoice, select_hybrid};
        let mut env = HashMap::from([("TERM".to_owned(), "xterm".to_owned())]);
        let caps = TerminalCapabilities::from_environment(&env);
        assert_eq!(caps.color, ColorLevel::Ansi16);
        assert!(select_hybrid(RendererChoice::Auto, &caps, &env, false));
        env.insert("NO_COLOR".to_owned(), String::new());
        let mono = TerminalCapabilities::from_environment(&env);
        assert_eq!(mono.color, ColorLevel::Monochrome);
        assert!(select_hybrid(RendererChoice::Hybrid, &mono, &env, false));
        assert!(select_hybrid(RendererChoice::Auto, &mono, &env, false));
        env.insert("TERM".to_owned(), "dumb".to_owned());
        let dumb = TerminalCapabilities::from_environment(&env);
        assert!(!select_hybrid(RendererChoice::Hybrid, &dumb, &env, false));
    }

    #[test]
    fn external_default_viewport_matches_projection_resolution() {
        let cells = external_default_viewport(Backend::Cells, 256, 75, 1.0);
        assert_eq!((cells.viewport.width, cells.viewport.height), (384, 225));
        let braille = external_default_viewport(Backend::Braille, 256, 75, 1.0);
        assert_eq!(
            (braille.viewport.width, braille.viewport.height),
            (512, 300)
        );
        let quadrant = external_default_viewport(Backend::Quadrant, 256, 75, 1.0);
        assert_eq!(
            (quadrant.viewport.width, quadrant.viewport.height),
            (768, 450)
        );
    }

    #[test]
    fn color_terminals_prefer_filled_quadrants_and_respect_explicit_selection() {
        let xterm = HashMap::from([("TERM".to_owned(), "xterm-256color".to_owned())]);
        assert!(should_prefer_quadrant(
            Backend::Auto,
            &TerminalCapabilities::from_environment(&xterm),
            &xterm
        ));
        let environment = HashMap::from([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("TERM_PROGRAM".to_owned(), "Apple_Terminal".to_owned()),
        ]);
        let capabilities = TerminalCapabilities::from_environment(&environment);
        assert!(should_prefer_quadrant(
            Backend::Auto,
            &capabilities,
            &environment,
        ));
        assert!(!should_prefer_quadrant(
            Backend::Halfblock,
            &capabilities,
            &environment,
        ));
    }

    #[test]
    fn doctor_report_retains_path_version_and_recovery() -> Result<(), Box<dyn Error>> {
        let ready = external_chrome_doctor_report(
            None,
            Ok(ExternalEngineDiagnostic::Ready {
                executable: PathBuf::from("/opt/chrome"),
                browser: ExternalBrowserMetadata {
                    protocol_version: "1.3".to_owned(),
                    product: "Chrome/123.0".to_owned(),
                    revision: "revision".to_owned(),
                    user_agent: "agent".to_owned(),
                    javascript_version: "v8".to_owned(),
                },
            }),
        );
        assert_eq!(ready.status, "ready");
        assert_eq!(ready.selected_executable.as_deref(), Some("/opt/chrome"));
        assert!(ready.execution.contains("termglide"));
        assert!(ready.recovery.contains("--browser-executable"));

        let unavailable = external_chrome_doctor_report(
            Some("/missing/chrome".to_owned()),
            Err(termglide::external::ExternalError::Engine(
                ExternalEngineError::ExecutableNotFound,
            )),
        );
        assert_eq!(unavailable.status, "unavailable");
        assert_eq!(
            unavailable.requested_executable.as_deref(),
            Some("/missing/chrome")
        );
        Ok(())
    }

    #[test]
    fn byte_and_viewport_parsers_reject_overflow_and_zero() {
        assert_eq!(
            ByteSize::from_str("2MiB").map(|value| value.0),
            Ok(2 * 1024 * 1024)
        );
        assert!(ByteSize::from_str("18446744073709551615GiB").is_err());
        assert!(ViewportArgument::from_str("0x10").is_err());
    }

    #[test]
    fn interactive_mode_requires_both_terminal_streams_and_no_command() {
        assert!(should_enter_interactive(false, true, true));
        assert!(!should_enter_interactive(false, false, true));
        assert!(!should_enter_interactive(false, true, false));
        assert!(!should_enter_interactive(true, true, true));
    }

    #[test]
    fn output_routing_identifies_dump_formats() -> Result<(), Box<dyn Error>> {
        let dom = Cli::try_parse_from([
            "termglide",
            "dump",
            "--format",
            "dom",
            "https://example.com",
        ])?;
        assert_eq!(external_output_kind(&dom), ExternalOutputKind::DumpDom);
        let accessibility = Cli::try_parse_from([
            "termglide",
            "dump",
            "--format",
            "accessibility",
            "https://example.com",
        ])?;
        assert_eq!(
            external_output_kind(&accessibility),
            ExternalOutputKind::DumpAccessibility
        );
        Ok(())
    }

    #[test]
    fn external_interactive_errors_use_typed_exit_categories() {
        let invalid_request =
            AppError::ExternalInteractive(ExternalInteractiveError::InvalidRequest {
                field: "terminal geometry",
            });
        assert_eq!(invalid_request.exit_code(), 2);
        let cdp_timeout =
            AppError::ExternalInteractive(ExternalInteractiveError::Cdp(CdpError::Timeout));
        assert_eq!(
            cdp_timeout.exit_code(),
            ErrorKind::Internal.automation_exit_code()
        );
    }

    #[test]
    fn command_dispatch_has_a_small_future() -> Result<(), Box<dyn Error>> {
        // Avoid embedding the interactive browser loop inside the signal race
        // for one-shot commands. Windows has a small default main-thread stack.
        let cli = Cli::try_parse_from(["termglide", "doctor"])?;
        let size = std::mem::size_of_val(&super::run(cli));
        assert!(size < 32 * 1024, "command dispatch occupies {size} bytes");
        Ok(())
    }
}
