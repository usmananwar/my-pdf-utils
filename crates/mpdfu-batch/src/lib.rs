//! Batch domain.
//!
//! Owns operations that apply a feature to many documents: the `batch`
//! verb. This crate depends only on `mpdfu-engine` and `mpdfu-runtime`;
//! it must not depend on either frontend or on other domain crates. Its
//! CLI handler module ([`cli`]) owns the verb while it is a stub.

/// Domain-owned CLI handlers for the batch verb.
pub mod cli;

pub use cli::HANDLERS;

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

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

/// Run a stub batch operation. Kept for compatibility with older
/// callers; new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("batch operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_batch_verbs() {
        assert_eq!(REGISTRATION.domain, "batch");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(verbs, vec!["batch"]);
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "batch");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("batch").is_err());
    }
}
