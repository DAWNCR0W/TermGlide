//! Reusable application surfaces for TermGlide hosts.

mod address_bar;
pub mod external;
pub mod external_interactive;
pub mod graphics;
mod hybrid;
pub mod interactive;
mod isolated;
mod links;
mod reader;
mod ui;

pub use ui::UiLanguage;

/// A self-contained document that works without an internet connection.
pub fn demo_url() -> String {
    let html = include_bytes!("../../../docs/demo.html");
    let encoded = url::form_urlencoded::byte_serialize(html)
        .collect::<String>()
        .replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

pub use external_interactive::{
    ExternalInteractiveCleanupError, ExternalInteractiveError, ExternalInteractiveExitReason,
    ExternalInteractiveLimits, ExternalInteractiveReport, ExternalInteractiveUnsupportedEvent,
    run_external_interactive, run_external_interactive_terminal,
};
