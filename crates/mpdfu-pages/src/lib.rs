//! Core page tools domain (stub).
//!
//! Owns page-level operations in later work: merge, split, reorder,
//! rotate, extract, and delete. This crate depends only on `mpdfu-engine`
//! and `mpdfu-runtime`; it must not depend on either frontend or on other
//! domain crates.

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[CommandSpec {
    verb: "pages",
    about: "Core page tools such as merge, split, reorder, rotate, extract, delete",
}];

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

/// Run a stub page operation. Stub: not implemented yet.
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("pages operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, run_stub};

    #[test]
    fn registration_has_one_command_and_screen() {
        assert_eq!(REGISTRATION.domain, "pages");
        assert_eq!(REGISTRATION.commands.len(), 1);
        assert_eq!(REGISTRATION.commands[0].verb, "pages");
        assert_eq!(REGISTRATION.screens.len(), 1);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("pages").is_err());
    }
}
