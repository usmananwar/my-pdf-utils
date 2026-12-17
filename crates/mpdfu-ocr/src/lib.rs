//! OCR domain: offline searchable PDFs and local language packs.
//!
//! Owns optical character recognition operations: `ocr` and `langpack`. This
//! crate depends only on `mpdfu-engine` and `mpdfu-runtime`; it never depends
//! on a frontend or another domain. The helper is a separate local process
//! and all language data is read from local files.
//!
//! The CLI handler ([`cli`]), the GUI-facing task ([`controller`]) and the
//! pack store ([`langpack`]) share the option model in [`options`], so both
//! frontends produce equivalent searchable PDFs for the same inputs.

/// Domain-owned CLI handlers for the OCR verbs.
pub mod cli;
/// Shared OCR task, progress seam and searchable-PDF pipeline.
pub mod controller;
/// Local OCR helper discovery, validation and invocation.
pub mod helper;
/// Offline local language-pack installation and inventory.
pub mod langpack;
/// Options and page-range parsing shared by the CLI and GUI.
pub mod options;

pub use cli::HANDLERS;
pub use controller::{
    NoopObserver, OcrForm, OcrSummary, OcrTask, ProgressObserver, execute_task, execute_task_list,
};
pub use langpack::{LangpackInfo, LangpackInstall, LangpackStore};
pub use options::{OcrOptions, OrientationMode, PageSelection, parse_page_range};

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        verb: "ocr",
        about: "Add a searchable text layer with offline OCR",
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

/// Legacy stub entry point kept for older callers.
///
/// New work goes through [`cli::dispatch`] or [`execute_task`].
///
/// # Errors
/// Always returns a "not implemented" error; it is retained only for source
/// compatibility and is not used by either frontend.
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
    fn legacy_stub_still_returns_not_implemented() {
        assert!(run_stub("ocr").is_err());
    }
}
