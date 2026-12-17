//! Security and signing domain.
//!
//! Owns protection and signature operations: `encrypt`, `decrypt`,
//! `permissions`, `sign`, `verify`, and `clear`. This crate depends only
//! on `mpdfu-engine` and `mpdfu-runtime`; it must not depend on either
//! frontend or on other domain crates.
//!
//! Encryption and permissions are implemented here:
//!
//! - [`encryption`] holds the shared request model and executor used by
//!   both frontends (AES-256 output, password rules, permission edits,
//!   output planning, dry-run, and structured results).
//! - [`controller`] is the frontend-neutral GUI form state for the
//!   security screen.
//! - [`cli`] owns the `encrypt`, `decrypt`, `permissions`, `sign`,
//!   `verify`, and `clear` handlers.

/// Certificates, private keys, protected key storage, and local trust.
pub mod certificate;
/// Domain-owned CLI handlers for the security verbs.
pub mod cli;
/// CMS SignedData construction and verification for PAdES signatures.
pub mod cms;
/// Frontend-neutral GUI state for the security screen.
pub mod controller;
/// Shared encryption and permission operations for both frontends.
pub mod encryption;
/// Signing, verification, and clearing requests shared by both frontends.
pub mod signing;

pub use cli::HANDLERS;
pub use controller::{SecurityAction, SecurityForm};
pub use encryption::{
    NoopObserver, PermissionEdits, SecurityProgressObserver, SecurityRequest, execute_request,
};

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        verb: "encrypt",
        about: "Encrypt a document with passwords and permissions",
    },
    CommandSpec {
        verb: "decrypt",
        about: "Remove encryption from a document with its password",
    },
    CommandSpec {
        verb: "permissions",
        about: "Inspect or change document permissions",
    },
    CommandSpec {
        verb: "sign",
        about: "Sign a document",
    },
    CommandSpec {
        verb: "verify",
        about: "Verify signatures on a document",
    },
    CommandSpec {
        verb: "clear",
        about: "Clear signatures from a document",
    },
];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "security",
    title: "Security & Signing",
    about: "Encrypt, set permissions, and sign documents",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "security",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a stub security operation. Kept for compatibility with older
/// callers; new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("security operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_security_verbs() {
        assert_eq!(REGISTRATION.domain, "security");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(
            verbs,
            vec![
                "encrypt",
                "decrypt",
                "permissions",
                "sign",
                "verify",
                "clear"
            ]
        );
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "security");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("sign").is_err());
    }
}
