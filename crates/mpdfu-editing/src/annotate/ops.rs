//! Editor-neutral annotation session: add, edit, delete, undo/redo, inventory,
//! and destructive whiteout application.
//!
//! Undo history is kept as snapshots of the in-memory PDF. A snapshot is an
//! unencrypted serialisation of the current document, so reopening it needs
//! no password and cannot leak one. Snapshots are taken before every
//! unapplied change and are discarded when a permanent whiteout is applied,
//! because redaction cannot be reversed.

use std::path::{Path, PathBuf};

use mpdfu_engine::{
    AnnotationFilter, AnnotationId, AnnotationPatch, AnnotationRecord, AnnotationType, Document,
    OperationSummary, PageBox, RedactionSummary,
};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::command::{DETERMINISTIC_PDF_TIMESTAMP, WriteOutcome};
use mpdfu_runtime::{MpdfuError, OperationContext, Result};

use super::model::AnnotationDraft;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Plan a deterministic output name beside the input for annotation saving.
///
/// No network, no time source, and no dependency on a CLI verb: the suffix is
/// fixed so repeated saves are predictable.
///
/// # Errors
/// Usage error when the input has no usable file name.
pub fn planned_output(input: &Path) -> Result<PathBuf> {
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| usage("the input path has no usable file name"))?;
    Ok(parent.join(format!("{stem}-annotated.pdf")))
}

/// One open document and its unapplied annotation edit history.
pub struct AnnotationSession {
    document: Document,
    source: PathBuf,
    source_bytes: u64,
    undo: Vec<Vec<u8>>,
    redo: Vec<Vec<u8>>,
}

// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::missing_fields_in_debug,
    reason = "snapshot bytes can contain document content and must never be logged"
)]
impl std::fmt::Debug for AnnotationSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnnotationSession")
            .field("source", &self.source)
            .field("pages", &self.document.page_count())
            .field("undo_depth", &self.undo.len())
            .field("redo_depth", &self.redo.len())
            .finish()
    }
}

impl AnnotationSession {
    /// Open an input document and take the initial snapshot.
    ///
    /// # Errors
    /// The runtime taxonomy for missing files, passwords, or malformed PDFs.
    pub fn open(path: &Path, password: Option<&str>) -> Result<Self> {
        let source_bytes = std::fs::metadata(path)
            .map_err(|err| MpdfuError::input_io(path, &err))?
            .len();
        let document = Document::open(path, password)?;
        Ok(Self {
            document,
            source: path.to_path_buf(),
            source_bytes,
            undo: Vec::new(),
            redo: Vec::new(),
        })
    }

    /// The document currently held by the session.
    #[must_use]
    pub const fn document(&self) -> &Document {
        &self.document
    }

    /// Input path this session was opened from.
    #[must_use]
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Exact input size in bytes.
    #[must_use]
    pub const fn source_bytes(&self) -> u64 {
        self.source_bytes
    }

    /// Number of reversible unapplied edits.
    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    /// Number of redoable edits.
    #[must_use]
    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    /// Whether an unapplied edit can be undone.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether an undone edit can be redone.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Serialised, unencrypted bytes of the current in-memory document.
    ///
    /// This is the safe way for a frontend background worker to operate on
    /// edits that have not been saved yet: annotations added in the session
    /// exist in these bytes even though the input file is untouched.
    ///
    /// # Errors
    /// Serialisation errors from the engine.
    pub fn snapshot_bytes(&mut self) -> Result<Vec<u8>> {
        self.document.to_bytes()
    }

    fn snapshot(&mut self) -> Result<Vec<u8>> {
        self.document.to_bytes()
    }

    fn restore(&mut self, bytes: &[u8]) -> Result<()> {
        self.document = Document::open_from_bytes(bytes, None)?;
        Ok(())
    }

    fn begin(&mut self) -> Result<Vec<u8>> {
        let before = self.snapshot()?;
        self.redo.clear();
        Ok(before)
    }

    fn rollback(&mut self, before: &[u8]) -> Result<()> {
        self.restore(before)
    }

    /// Create a standard annotation from a draft.
    ///
    /// # Errors
    /// Draft validation errors, engine errors for a bad anchor or geometry,
    /// and unsupported-input errors if the snapshot cannot be serialised.
    pub fn add(&mut self, draft: &AnnotationDraft) -> Result<AnnotationId> {
        draft.validate()?;
        let before = self.begin()?;
        let spec = draft.spec();
        match self.document.add_annotation(&spec) {
            Ok(id) => {
                self.undo.push(before);
                Ok(id)
            }
            Err(error) => {
                self.rollback(&before)?;
                Err(error)
            }
        }
    }

    /// Edit an existing unapplied annotation.
    ///
    /// # Errors
    /// Usage error for an empty or invalid patch, unknown handle, or a
    /// snapshot failure.
    pub fn edit(&mut self, id: AnnotationId, patch: &AnnotationPatch) -> Result<()> {
        let before = self.begin()?;
        match self.document.update_annotation(id, patch) {
            Ok(()) => {
                self.undo.push(before);
                Ok(())
            }
            Err(error) => {
                self.rollback(&before)?;
                Err(error)
            }
        }
    }

    /// Move and/or resize an annotation, keeping its dependent geometry and
    /// appearance consistent.
    ///
    /// # Errors
    /// Engine validation errors for an invalid rectangle, unknown handle, or
    /// a snapshot failure.
    pub fn retarget(&mut self, id: AnnotationId, rect: PageBox) -> Result<()> {
        let before = self.begin()?;
        match self.document.retarget_annotation(id, rect) {
            Ok(()) => {
                self.undo.push(before);
                Ok(())
            }
            Err(error) => {
                self.rollback(&before)?;
                Err(error)
            }
        }
    }

    /// Delete an annotation from the in-memory document.
    ///
    /// # Errors
    /// Usage error for an unknown handle, or a snapshot failure.
    pub fn delete(&mut self, id: AnnotationId) -> Result<()> {
        let before = self.begin()?;
        match self.document.delete_annotation(id) {
            Ok(()) => {
                self.undo.push(before);
                Ok(())
            }
            Err(error) => {
                self.rollback(&before)?;
                Err(error)
            }
        }
    }

    /// Undo the most recent unapplied edit.
    ///
    /// Returns `false` when there is nothing to undo.
    ///
    /// # Errors
    /// Unsupported-input category when a snapshot cannot be reopened.
    pub fn undo(&mut self) -> Result<bool> {
        let Some(before) = self.undo.pop() else {
            return Ok(false);
        };
        let current = self.snapshot()?;
        match self.restore(&before) {
            Ok(()) => {
                self.redo.push(current);
                Ok(true)
            }
            Err(error) => {
                self.undo.push(before);
                Err(error)
            }
        }
    }

    /// Redo the most recently undone edit.
    ///
    /// Returns `false` when there is nothing to redo.
    ///
    /// # Errors
    /// Unsupported-input category when a snapshot cannot be reopened.
    pub fn redo(&mut self) -> Result<bool> {
        let Some(after) = self.redo.pop() else {
            return Ok(false);
        };
        let current = self.snapshot()?;
        match self.restore(&after) {
            Ok(()) => {
                self.undo.push(current);
                Ok(true)
            }
            Err(error) => {
                self.redo.push(after);
                Err(error)
            }
        }
    }

    /// List annotations, optionally filtered by kind, page, author, or text.
    ///
    /// # Errors
    /// Propagates engine inventory errors.
    pub fn inventory(&self, filter: &AnnotationFilter) -> Result<Vec<AnnotationRecord>> {
        self.document.annotation_inventory(filter)
    }

    /// Read one annotation by handle.
    ///
    /// # Errors
    /// Propagates engine lookup errors.
    pub fn annotation(&self, id: AnnotationId) -> Result<Option<AnnotationRecord>> {
        self.document.annotation(id)
    }

    /// Permanently apply a whiteout through the true-redaction pipeline.
    ///
    /// The caller must pass explicit `confirmed = true` after showing the
    /// destructive consequences. On success the undo/redo history is cleared
    /// and every annotation in the document is removed, matching redaction
    /// semantics; no whiteout annotation remains.
    ///
    /// # Errors
    /// Usage error for an unknown handle, a non-whiteout annotation, or
    /// missing confirmation; redaction errors for a page that cannot be
    /// rendered.
    pub fn apply_whiteout(
        &mut self,
        id: AnnotationId,
        confirmed: bool,
    ) -> Result<RedactionSummary> {
        let before = self.snapshot()?;
        match self.document.apply_whiteout_annotation(id, confirmed) {
            Ok(summary) => {
                self.undo.clear();
                self.redo.clear();
                Ok(summary)
            }
            Err(error) => {
                self.rollback(&before)?;
                Err(error)
            }
        }
    }

    /// Save the current document to an explicit path through the runtime
    /// atomic-write API, honouring the context's overwrite and dry-run
    /// policy. The input path is always refused as an output.
    ///
    /// # Errors
    /// Output-collision, usage, or I/O errors from the runtime context, and
    /// serialisation errors from the engine.
    pub fn save(&mut self, path: &Path, context: &OperationContext) -> Result<WriteOutcome> {
        context.ensure_output_not_input(&self.source, path)?;
        context.ensure_output_writable(path)?;
        if context.deterministic {
            self.document
                .normalize_timestamps(DETERMINISTIC_PDF_TIMESTAMP)?;
        }
        let bytes = self.document.to_bytes()?;
        context.write_output(path, &bytes)
    }

    /// Save the current document with direct write options (used by tests and
    /// callers that manage their own collision policy).
    ///
    /// # Errors
    /// See [`Document::save_as`].
    pub fn save_as(&mut self, path: &Path, options: &WriteOptions) -> Result<OperationSummary> {
        self.document.save_as(path, options)
    }

    /// Whether the document currently contains any whiteout annotation.
    ///
    /// # Errors
    /// Propagates engine inventory errors.
    pub fn has_whiteout(&self) -> Result<bool> {
        Ok(!self
            .inventory(&AnnotationFilter::new().with_kind(AnnotationType::Whiteout))?
            .is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::{AnnotationSession, planned_output};
    use crate::annotate::model::{AnnotationDraft, AnnotationTool};
    use mpdfu_engine::{AnnotationFilter, AnnotationPatch, AnnotationType, PageBox};
    use std::path::Path;

    fn fixture(pages: u32) -> Vec<u8> {
        // The engine's generator is test-only there, so use a small local one
        // with the same structure: a valid page tree with selectable text.
        let mut objects: Vec<(u32, String)> = Vec::new();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        let ids: Vec<u32> = (0..pages).map(|index| 3 + index * 3).collect();
        let kids: Vec<String> = ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages
            ),
        ));
        for id in &ids {
            let content = "BT /F1 12 Tf 1 0 0 1 50 700 Tm (Review this text) Tj ET\n";
            objects.push((*id, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents {} 0 R /Resources << /Font << /F1 {} 0 R >> >> >>", id + 1, id + 2)));
            objects.push((
                id + 1,
                format!(
                    "<< /Length {} >>\nstream\n{content}endstream",
                    content.len()
                ),
            ));
            objects.push((
                id + 2,
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            ));
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (number, body) in &objects {
            offsets.push((*number, out.len()));
            out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref = out.len();
        let size = objects.iter().map(|(n, _)| *n).max().unwrap_or(0) + 1;
        out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for number in 1..size {
            let offset = offsets
                .iter()
                .find(|(n, _)| *n == number)
                .map_or(0, |(_, o)| *o);
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn session(pages: u32) -> TestResult<AnnotationSession> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input.pdf");
        std::fs::write(&path, fixture(pages))?;
        // Keep the temp directory alive for the duration of the test by
        // leaking it deliberately: the session owns no path-dependent state
        // after opening, and the OS reclaims the folder at process exit.
        let leaked = Box::leak(Box::new(dir));
        let _ = leaked;
        Ok(AnnotationSession::open(&path, None)?)
    }

    fn rect() -> PageBox {
        PageBox {
            x1: 10.0,
            y1: 10.0,
            x2: 60.0,
            y2: 50.0,
        }
    }

    #[test]
    fn add_edit_delete_and_undo_redo_round_trip() -> TestResult<()> {
        let mut session = session(1)?;
        let draft = AnnotationDraft::new(AnnotationTool::Note, 1, rect());
        let id = session.add(&draft)?;
        assert!(session.can_undo());
        assert_eq!(session.inventory(&AnnotationFilter::new())?.len(), 1);

        session.edit(id, &AnnotationPatch::new().with_contents("edited"))?;
        assert_eq!(
            session
                .annotation(id)?
                .ok_or("annotation missing")?
                .contents
                .as_deref(),
            Some("edited")
        );

        assert!(session.undo()?);
        assert!(
            session
                .annotation(id)?
                .ok_or("annotation missing")?
                .contents
                .as_deref()
                .unwrap_or("")
                .is_empty()
        );
        assert!(session.redo()?);
        assert_eq!(
            session
                .annotation(id)?
                .ok_or("annotation missing")?
                .contents
                .as_deref(),
            Some("edited")
        );

        session.delete(id)?;
        assert!(session.annotation(id)?.is_none());
        assert!(session.undo()?);
        assert!(session.annotation(id)?.is_some());
        Ok(())
    }

    #[test]
    fn markup_draft_anchors_to_real_text() -> TestResult<()> {
        let mut session = session(1)?;
        let mut draft = AnnotationDraft::new(
            AnnotationTool::Highlight,
            1,
            PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
            },
        );
        draft.markup_text = "Review this text".to_owned();
        let id = session.add(&draft)?;
        let record = session.annotation(id)?.ok_or("markup missing")?;
        assert_eq!(record.kind, AnnotationType::Highlight);
        assert_eq!(record.quad_points.len(), 4);
        Ok(())
    }

    #[test]
    fn whiteout_requires_confirmation_and_clears_history() -> TestResult<()> {
        let mut session = session(1)?;
        let id = session.add(&AnnotationDraft::new(AnnotationTool::Whiteout, 1, rect()))?;
        assert!(session.apply_whiteout(id, false).is_err());
        assert!(session.can_undo());
        let summary = session.apply_whiteout(id, true)?;
        assert_eq!(summary.pages_redacted, vec![1]);
        assert!(!session.can_undo());
        assert!(!session.has_whiteout()?);
        assert!(session.inventory(&AnnotationFilter::new())?.is_empty());
        Ok(())
    }

    #[test]
    fn output_planning_is_deterministic() -> TestResult<()> {
        let path = planned_output(Path::new("C:/docs/report.pdf"))?;
        assert_eq!(
            path.file_name().and_then(|v| v.to_str()),
            Some("report-annotated.pdf")
        );
        Ok(())
    }
}
