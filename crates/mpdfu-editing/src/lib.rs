//! Editing and redaction domain.
//!
//! Owns content-editing operations: `compress`, `redact`, `watermark`,
//! `header-footer`, `page-numbers`, `insert`, and `flatten`, plus visual
//! document comparison ([`compare`]). This crate depends only on
//! `mpdfu-engine` and `mpdfu-runtime`; it must not depend on either
//! frontend or on other domain crates. Its CLI handler module ([`cli`])
//! owns the verbs while they are stubs.

/// Annotation authoring, editing, inventory, and local export.
pub mod annotate;
/// Domain-owned CLI handlers for the editing verbs.
pub mod cli;
/// Visual document comparison: page rendering, difference regions,
/// exact page-count/page-size reporting, and local report export.
pub mod compare;
/// Size/quality compression job shared by the CLI and GUI.
pub mod compress;
/// In-place page-layout editing: session, commands, and undo/redo. GUI-only.
pub mod edit;
/// Insert tools: watermarks, headers/footers, page numbers, content
/// insertion, presets, batch runs, and flattening.
pub mod insert;
/// True redaction job shared by the CLI and GUI.
pub mod redact;

pub use annotate::{
    AnnotationDraft, AnnotationSession, AnnotationTool, InventoryFormat, StampMode,
    export_inventory, planned_output,
};
pub use cli::HANDLERS;
pub use compare::{
    CompareObserver, CompareOutcome, CompareSession, CompareTask, NoopCompareObserver,
    compare_documents,
};
pub use compress::{
    CompressJob, CompressObserver, CompressOutcome, NoopCompressObserver, execute_compress,
};
pub use edit::{
    EditCommand, EditOutcome, EditSession, EditTool, GeometryScope, ImageSource, MAX_EDIT_HISTORY,
    PageSelection, SaveOutcome, TextStyle,
};
pub use insert::{
    InsertForm, InsertJob, InsertOperation, InsertOutcome, InsertPresets, InsertTool, execute_job,
};
pub use redact::{NoopRedactObserver, RedactJob, RedactObserver, RedactOutcome, execute_redact};

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        verb: "compress",
        about: "Compress a document with a size/quality profile",
    },
    CommandSpec {
        verb: "redact",
        about: "Permanently remove sensitive content",
    },
    CommandSpec {
        verb: "watermark",
        about: "Apply a text or image watermark",
    },
    CommandSpec {
        verb: "header-footer",
        about: "Add or edit headers and footers",
    },
    CommandSpec {
        verb: "page-numbers",
        about: "Add automatic page numbers",
    },
    CommandSpec {
        verb: "insert",
        about: "Insert pages or content into a document",
    },
    CommandSpec {
        verb: "flatten",
        about: "Flatten dynamic content into static page content",
    },
];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "editing",
    title: "Edit & Redact",
    about: "Edit content and permanently redact sensitive regions",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "editing",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a stub editing operation. Kept for compatibility with older
/// callers; new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("editing operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_editing_verbs() {
        assert_eq!(REGISTRATION.domain, "editing");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(
            verbs,
            vec![
                "compress",
                "redact",
                "watermark",
                "header-footer",
                "page-numbers",
                "insert",
                "flatten"
            ]
        );
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "editing");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("compress").is_err());
    }
}
