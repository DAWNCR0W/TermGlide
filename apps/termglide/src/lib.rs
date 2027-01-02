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

pub use external_interactive::{
    ExternalInteractiveCleanupError, ExternalInteractiveError, ExternalInteractiveExitReason,
    ExternalInteractiveLimits, ExternalInteractiveReport, ExternalInteractiveUnsupportedEvent,
    run_external_interactive, run_external_interactive_terminal,
};
