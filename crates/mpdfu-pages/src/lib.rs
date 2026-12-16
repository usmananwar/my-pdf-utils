//! Core page tools domain.
//!
//! Owns page-level operations: `inspect`, `merge`, `split`, `extract`,
//! `rotate`, and `mix`. This crate depends only on `mpdfu-engine` and
//! `mpdfu-runtime`; it must not depend on either frontend or on other
//! domain crates. Its CLI handler module ([`cli`]) owns the verbs'
//! parsing, human reports, and structured results.

/// Domain-owned CLI handlers for the page verbs.
pub mod cli;

pub use cli::HANDLERS;

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        verb: "inspect",
        about: "Show document information: pages, sizes, version, fields, and metadata",
    },
    CommandSpec {
        verb: "merge",
        about: "Merge multiple documents into one",
    },
    CommandSpec {
        verb: "split",
        about: "Split a document into parts",
    },
    CommandSpec {
        verb: "extract",
        about: "Extract selected pages into a new document",
    },
    CommandSpec {
        verb: "rotate",
        about: "Rotate pages",
    },
    CommandSpec {
        verb: "mix",
        about: "Intermix pages from multiple documents round-robin",
    },
];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "pages",
    title: "Page Tools",
    about: "Merge, split, reorder, rotate, extract, and delete pages",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "pages",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a stub page operation. Kept for compatibility with older callers;
/// new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("pages operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{COMMANDS, REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_pages_verbs() {
        assert_eq!(REGISTRATION.domain, "pages");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(
            verbs,
            vec!["inspect", "merge", "split", "extract", "rotate", "mix"]
        );
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "pages");
        // Every registered verb has a handler entry, in the same order.
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
        assert_eq!(COMMANDS.len(), REGISTRATION.commands.len());
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("merge").is_err());
    }
}
