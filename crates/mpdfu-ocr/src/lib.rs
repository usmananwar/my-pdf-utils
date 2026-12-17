//! OCR domain.
//!
//! Owns optical character recognition operations: `ocr` and `langpack`.
//! This crate depends only on `mpdfu-engine` and `mpdfu-runtime`; it
//! must not depend on either frontend or on other domain crates. Its
//! CLI handler module ([`cli`]) owns the verbs while they are stubs.

/// Domain-owned CLI handlers for the OCR verbs.
pub mod cli;

pub use cli::HANDLERS;

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        verb: "ocr",
        about: "Add a searchable text layer with OCR",
    },
    CommandSpec {
        verb: "langpack",
        about: "Manage local OCR language packs",
    },
];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "ocr",
    title: "OCR",
    about: "Recognize text in scanned pages",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "ocr",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a stub OCR operation. Kept for compatibility with older callers;
/// new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("ocr operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_ocr_verbs() {
        assert_eq!(REGISTRATION.domain, "ocr");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(verbs, vec!["ocr", "langpack"]);
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "ocr");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("ocr").is_err());
    }
}
