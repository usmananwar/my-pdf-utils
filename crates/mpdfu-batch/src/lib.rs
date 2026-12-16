//! Batch domain.
//!
//! Owns the generic job runner that applies one non-interactive operation to
//! many documents. This crate depends only on `mpdfu-engine` and
//! `mpdfu-runtime`; it must not depend on either frontend or on another
//! domain. Any implemented CLI verb becomes batchable through the subprocess
//! executor without editing this crate ([`runner::SubprocessExecutor`]).
//!
//! Layering choice: the batch core does **not** link feature domains. Instead
//! it launches the local `mpdfu` executable with an explicit argv and reads
//! its `--json` envelope. That keeps the strict dependency graph intact and
//! makes the CLI and GUI share one execution path.

/// CLI handler and flag parsing for the `batch` verb.
pub mod cli;
/// Generic runner with deterministic naming, cancellation, and cleanup.
pub mod engine;
/// Local report model, redaction, and atomic report writing.
pub mod report;
/// Executor seam and the local subprocess implementation.
pub mod runner;
/// Job model, validation, and argument-template grammar.
pub mod spec;

pub use cli::HANDLERS;

use mpdfu_runtime::{CommandSpec, DomainRegistration, ScreenSpec};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[CommandSpec {
    verb: "batch",
    about: "Apply an operation to many documents",
}];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "batch",
    title: "Batch",
    about: "Apply an operation to many documents at once",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "batch",
    commands: COMMANDS,
    screens: SCREENS,
};

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli};

    #[test]
    fn registration_covers_the_batch_verbs() {
        assert_eq!(REGISTRATION.domain, "batch");
        let verbs: Vec<&str> = REGISTRATION
            .commands
            .iter()
            .map(|command| command.verb)
            .collect();
        assert_eq!(verbs, vec!["batch"]);
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "batch");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn handler_usage_documents_the_new_verb() {
        let handler = cli::HANDLERS[0];
        assert!(handler.usage.contains("--operation"));
        assert!(handler.usage.contains("--input"));
    }
}
