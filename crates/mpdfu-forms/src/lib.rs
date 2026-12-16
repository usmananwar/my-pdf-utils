//! Forms domain.
//!
//! Owns interactive-form operations: the `form` verb family (inspect,
//! fill, export, import, reset, flatten, create, edit, delete, tab-order)
//! and the GUI forms screen model. This crate depends only on
//! `mpdfu-engine` and `mpdfu-runtime`; it must not depend on either
//! frontend or on other domain crates.
//!
//! Layout:
//!
//! - [`model`]: plain-data form model, tasks, formats, and reports.
//! - [`exchange`]: FDF, XFDF, JSON, and CSV codecs.
//! - [`ops`]: execution shared by the CLI and the GUI controller.
//! - [`controller`]: frontend-neutral GUI form state and Tab traversal.
//! - [`cli`]: the domain-owned CLI handler for `form`.
//!
//! Field editing itself lives in the shared engine (`mpdfu-engine`), which
//! owns all PDF parsing and writing; this crate composes those APIs into
//! user-facing operations and data exchange.

/// Domain-owned CLI handlers for the forms verb.
pub mod cli;
/// Frontend-neutral GUI form model and tab traversal.
pub mod controller;
/// Form-data codecs: FDF, XFDF, JSON, CSV.
pub mod exchange;
/// Plain-data form model shared by the frontends.
pub mod model;
/// Shared forms operations (plan + execute).
pub mod ops;

pub use cli::HANDLERS;
pub use controller::{FormsForm, TabTraversal};
pub use model::{
    DataFormat, FieldSet, FormData, FormDataEntry, FormOperation, FormProgressObserver, FormTask,
    ImportReport, MismatchPolicy, NoopObserver, field_kind_from_name,
};
pub use ops::{execute_task, form_data_from_report, inspect};

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[CommandSpec {
    verb: "form",
    about: "Inspect and edit document form fields: fill, create, edit, flatten, tab order, data exchange",
}];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "forms",
    title: "Forms",
    about: "Inspect, fill, edit, and flatten interactive form fields",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "forms",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a legacy stub forms operation. Kept for compatibility with older
/// callers; new work goes through [`cli::dispatch`] or [`ops::execute_task`].
///
/// # Errors
/// Always returns a "not implemented" error; the stub is retained only so
/// older embeddings keep compiling.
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
