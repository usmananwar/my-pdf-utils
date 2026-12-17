//! Annotation authoring domain: drafts, session control, and local inventory
//! export.
//!
//! The GUI owns interaction and layout; this module owns the editor-neutral
//! state machine and the optional local export. All PDF objects are created
//! by `mpdfu-engine`, which guarantees that every annotation is a standard
//! PDF annotation rather than a drawing on the page content stream.
//!
//! The user-facing guide is `docs/annotations.md` in the repository.

pub mod export;
pub mod model;
pub mod ops;

pub use export::{InventoryFormat, export_inventory, to_csv, to_json};
pub use model::{AnnotationDraft, AnnotationTool, StampMode, builtin_stamps};
pub use ops::{AnnotationSession, planned_output};

#[cfg(test)]
mod tests {
    use super::{AnnotationTool, builtin_stamps};

    #[test]
    fn palette_covers_every_required_tool() {
        assert_eq!(AnnotationTool::all().len(), 11);
        for tool in AnnotationTool::all() {
            assert!(!tool.identifier().is_empty());
        }
        assert!(builtin_stamps().contains(&"Approved"));
        assert!(builtin_stamps().contains(&"Draft"));
        assert!(builtin_stamps().contains(&"Confidential"));
    }
}
