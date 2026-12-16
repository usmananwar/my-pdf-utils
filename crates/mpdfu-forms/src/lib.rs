//! Forms domain.
//!
//! Owns fillable-form operations: the `form` verb family. This crate
//! depends only on `mpdfu-engine` and `mpdfu-runtime`; it must not
//! depend on either frontend or on other domain crates. Its CLI handler
//! module ([`cli`]) owns the verb while it is a stub.

/// Domain-owned CLI handlers for the forms verb.
pub mod cli;

pub use cli::HANDLERS;

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[CommandSpec {
    verb: "form",
    about: "Inspect and fill document form fields",
}];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "forms",
    title: "Forms",
    about: "Inspect and fill form fields",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "forms",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a stub forms operation. Kept for compatibility with older
/// callers; new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("forms operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_forms_verbs() {
        assert_eq!(REGISTRATION.domain, "forms");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(verbs, vec!["form"]);
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "forms");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("form").is_err());
    }
}
