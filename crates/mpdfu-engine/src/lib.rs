//! Shared PDF document engine: open, inspect, render, page primitives,
//! and atomic save.
//!
//! This crate is the single place where PDF bytes are parsed, rendered,
//! and written. Feature domains and frontends talk to documents through
//! [`Document`] and the plain-data [`DocumentInfo`] model, and every
//! failure is reported as a `mpdfu-runtime` error with its stable exit
//! code (password problems exit 4, malformed input exits 5, missing
//! input exits 3, output collisions exit 6).
//!
//! ## Opening and inspecting
//!
//! ```no_run
//! use std::path::Path;
//! use mpdfu_engine::PdfEngine;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let engine = PdfEngine::new();
//!     let info = engine.inspect_document(Path::new("report.pdf"))?;
//!     println!("{} page(s), PDF {}", info.page_count, info.pdf_version);
//!     let mut doc = engine.open(Path::new("report.pdf"), None)?;
//!     let summary = doc.save_as(Path::new("report-copy.pdf"), &Default::default())?;
//!     println!("saved {} page(s); warnings: {:?}", summary.pages_after, summary.warnings);
//!     Ok(())
//! }
//! ```
//!
//! Password-protected files open with the correct user or owner
//! password through [`PdfEngine::open`]; wrong or missing passwords
//! return the runtime password error and no password or key material
//! is retained in returned values, errors, or debug output.
//!
//! ## Rendering
//!
//! [`Document::render_page`] rasterises one page at a requested DPI to
//! an RGBA8 buffer using the pure-Rust `hayro` rasterizer. Only the
//! requested page is ever rasterised, sizes are capped, and repeated
//! renders at the same scale are cached per document.
//!
//! ## Page operations and saving
//!
//! [`Document::remove_pages`], [`Document::reorder_pages`],
//! [`Document::append_blank_pages`], [`Document::rotate_page`],
//! [`Document::extract_pages`], and [`Document::import_pages`] edit the
//! in-memory page tree while preserving outlines, annotations, forms,
//! metadata, and attachments where the format allows; unavoidable loss
//! is reported in [`OperationSummary::warnings`] rather than dropped
//! silently. [`Document::extract_to_document`] is the in-memory core of
//! extraction for frontends that combine page subsets, and
//! [`Document::replace_outlines`] rewrites the bookmark tree from plain
//! entries. [`Document::save_as`] writes through the runtime
//! atomic-write API, so the input file is never touched unless the
//! caller explicitly enables overwrite.
//!
//! Form handling for combined documents is exposed as
//! [`Document::form_field_collisions`] (a non-mutating report) and
//! [`Document::resolve_form_field_collisions`] with a
//! [`FormFieldCollisionPolicy`] (rename duplicates uniquely, keep them, or
//! drop the interactive form). [`Document::normalize_timestamps`] fixes
//! the information dates for deterministic output.
//!
//! ## Known limitations
//!
//! - Saved copies of documents opened from encrypted files are written
//!   unencrypted; the operation summary says so. (Re-encryption belongs
//!   to the security domain.)
//! - Outline entries are rebuilt during page surgery, so per-entry
//!   styling (colour, bold/italic flags) may not survive; titles,
//!   levels, and target pages do.
//! - Duplicate outline titles may be merged by the table-of-contents
//!   reader used for inspection.
//! - Very large inputs over [`MAX_INPUT_BYTES`] and renders over the
//!   caps in [`crate::render`] are rejected instead of risking memory
//!   exhaustion. Files with no readable catalog/page tree are rejected
//!   as unsupported even when lenient parsing recovers their objects.

mod annotations;
mod compress;
mod content_ops;
pub mod document;
/// Additive in-place page-layout editing APIs: object inspection, surgical
/// content-stream edits, page geometry, font embedding, and image extraction.
pub mod editing;
pub mod model;
/// Additive read-only helpers for document readers: page text lines and
/// resolved link targets.
pub mod reader;
mod redact;
pub mod render;
pub mod security;
pub mod signature;
#[cfg(test)]
mod test_support;

mod form_appearance;
mod form_field;
mod form_flatten;
mod form_ops;
mod image_import;
mod ocr_text;
mod page_ops;

pub use annotations::{
    AnnotationFilter, AnnotationId, AnnotationPatch, AnnotationRecord, AnnotationSpec,
    AnnotationType, LineEnding, MIN_ANNOTATION_EXTENT, count_by_kind, inflate_to_minimum,
};
pub use compress::{
    CompressionPreview, CompressionProfile, CompressionSummary, compress_document,
    compression_preview, compression_quality_score,
};
pub use content_ops::{
    AnnotationFlattenOptions, AnnotationFlattenSummary, ImageColorSpace, ImageOverlay,
    LinkAnnotation, LinkBorder, LinkHighlight, MAX_OVERLAY_IMAGE_PIXELS, OverlaySummary, PdfImage,
    StandardFont, TextOverlay, TextPlacement, TextPreset, estimated_text_width,
};
pub use document::{Document, MAX_INPUT_BYTES};
pub use editing::{
    DEFAULT_FONT_FAMILY, EditTransaction, EditableKind, EditableObject, EmbeddedImage, FontCatalog,
    FontRequest, FontResolution, FontStyle, GeometryChange, GeometryKey, GeometryValue,
    ImageFormat, MAX_EDITABLE_PAGE_OPS, NonEditableReason, PageEditInfo, PageGeometry,
    PageSnapshot, SystemFont,
};
pub use image_import::MAX_IMAGE_PIXELS;
pub use model::{
    AcroFieldEdit, AcroFieldInfo, AcroFieldKind, AcroFormReport, AnnotationInfo,
    DEFAULT_RENDER_DPI, DocumentInfo, DocumentMetadata, EmbeddedFileInfo, EncryptionInfo,
    FieldAlignment, FlattenOptions, FormFieldChange, FormFieldCollision, FormFieldCollisionPolicy,
    FormFieldCollisionReport, FormFieldInfo, FormFieldRename, FormOperationSummary, NewAcroField,
    OperationSummary, OutlineEntry, PageBox, PageInfo, PageSize, PageTabOrder, PushButtonAction,
    RenderOptions, RenderedPage, XfaInfo,
};
pub use ocr_text::{OcrLayerSummary, SearchableWord, effective_display_rotation, layer_text_basis};
pub use reader::{LinkTarget, PageLink, PageTextLine};
pub use redact::{
    RedactionRect, RedactionSpec, RedactionSummary, apply_permanent_whiteout, redact_document,
};
pub use render::{MAX_RENDER_DIMENSION, MAX_RENDER_PIXELS};
pub use security::{EncryptionWriteOptions, Permission, PermissionSet};
pub use signature::{
    ClearReport, ClearedSignature, PreparedSignature, SIGNATURE_CONTENTS_CAPACITY,
    SignatureAppearance, SignatureEntry, SignatureSelection, SignatureSpec,
};

use std::path::Path;

use mpdfu_runtime::Result;

/// Stable identifier reported by the engine.
pub const ENGINE_NAME: &str = "mpdfu-engine";

/// Handle to the shared document engine.
///
/// The engine itself is stateless; all document state lives in
/// [`Document`]. Create one with [`PdfEngine::new`], the `Default`
/// implementation, or the unit value `PdfEngine`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PdfEngine;

impl PdfEngine {
    /// Create a new engine handle.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Open the document at `path`.
    ///
    /// `password` is the user or owner password for protected files
    /// (`None` for plain files, and also accepted for files whose user
    /// password is empty).
    ///
    /// # Errors
    ///
    /// - [`mpdfu_runtime::MpdfuError::InputUnavailable`] (exit 3) when
    ///   the file cannot be read.
    /// - Password category (exit 4) when a password is required but
    ///   missing, or when the supplied password is wrong.
    /// - [`mpdfu_runtime::MpdfuError::Unsupported`] (exit 5) when the
    ///   file is malformed or uses an unsupported feature.
    pub fn open(&self, path: &Path, password: Option<&str>) -> Result<Document> {
        Document::open(path, password)
    }

    /// Inspect the document at `path` without a password.
    ///
    /// Equivalent to opening with no password and calling
    /// [`Document::inspect`]; protected files with a non-empty user
    /// password return the password-required error.
    ///
    /// # Errors
    /// Same categories as [`PdfEngine::open`].
    pub fn inspect_document(&self, path: &Path) -> Result<DocumentInfo> {
        self.inspect_document_with_password(path, None)
    }

    /// Inspect the document at `path`, optionally supplying a password.
    ///
    /// # Errors
    /// Same categories as [`PdfEngine::open`].
    pub fn inspect_document_with_password(
        &self,
        path: &Path,
        password: Option<&str>,
    ) -> Result<DocumentInfo> {
        let document = Document::open(path, password)?;
        Ok(document.inspect())
    }
}

#[cfg(test)]
mod tests {
    use super::{DocumentInfo, ENGINE_NAME, PdfEngine};
    use std::path::Path;

    #[test]
    fn engine_name_is_stable() {
        assert_eq!(ENGINE_NAME, "mpdfu-engine");
        let _engine = PdfEngine::new();
    }

    #[test]
    fn document_info_default_is_constructible() {
        let info = DocumentInfo {
            page_count: 2,
            ..DocumentInfo::default()
        };
        assert_eq!(info.page_count, 2);
        assert!(info.pages.is_empty());
        assert!(!info.encryption.encrypted);
    }

    #[test]
    fn inspect_missing_file_is_input_unavailable() {
        let engine = PdfEngine::new();
        let err = engine.inspect_document(Path::new("definitely-missing-fixture.pdf"));
        assert!(err.is_err(), "missing file must not inspect successfully");
        if let Err(err) = err {
            assert_eq!(err.exit_code(), 3);
        }
    }
}
