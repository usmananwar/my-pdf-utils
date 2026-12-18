//! Per-document editing session with undo/redo and explicit save semantics.

use std::path::{Path, PathBuf};

use mpdfu_engine::{Document, DocumentInfo, EditTransaction, PageEditInfo};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::{MpdfuError, Result};

use super::model::{EditCommand, EditOutcome, MAX_EDIT_HISTORY, SaveOutcome};
use super::ops::apply_command;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// A single document's interactive editing state.
///
/// The untouched input file is never written: all commands mutate only the
/// in-memory [`Document`], and disk writes require an explicit save call.
/// Checkpoints store the exact page-content spans changed by each command, so
/// undo/redo is byte-exact without keeping a full copy of the document.
#[derive(Debug)]
pub struct EditSession {
    document: Document,
    source: PathBuf,
    was_encrypted: bool,
    baseline: DocumentInfo,
    undo: Vec<EditTransaction>,
    redo: Vec<EditTransaction>,
    dirty: bool,
    revision: u64,
    notices: Vec<String>,
}

impl EditSession {
    /// Open `path` as a new editing session.
    ///
    /// # Errors
    /// Propagates the engine's open errors (missing input, password, malformed
    /// or oversized file).
    pub fn open(path: &Path, password: Option<&str>) -> Result<Self> {
        let document = Document::open(path, password)?;
        Ok(Self::from_document(document, path))
    }

    /// Wrap an already opened document in a session (useful for tests and for
    /// callers that opened with custom options).
    #[must_use]
    pub fn from_document(document: Document, source: &Path) -> Self {
        let was_encrypted = document.was_encrypted();
        let baseline = document.inspect();
        Self {
            document,
            source: source.to_path_buf(),
            was_encrypted,
            baseline,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            revision: 0,
            notices: Vec::new(),
        }
    }

    /// A detached copy for background jobs: it shares no undo state but keeps
    /// the source path, encryption hint, and baseline feature inventory.
    ///
    /// # Errors
    /// Unsupported-input category when the working document cannot be
    /// serialised or reopened.
    pub fn fork_for_job(&self) -> Result<Self> {
        let document = self.document.fork_for_session()?;
        let mut forked = Self::from_document(document, &self.source);
        forked.was_encrypted = self.was_encrypted;
        forked.baseline = self.baseline.clone();
        forked.revision = self.revision;
        forked.notices.clone_from(&self.notices);
        Ok(forked)
    }

    /// Path this session was opened from.
    #[must_use]
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Whether the source file was encrypted.
    #[must_use]
    pub fn was_encrypted(&self) -> bool {
        self.was_encrypted
    }

    /// Page count of the working document.
    #[must_use]
    pub fn page_count(&self) -> u32 {
        self.document.page_count()
    }

    /// Editable objects on one page.
    ///
    /// # Errors
    /// Usage error for an out-of-range page.
    pub fn page(&self, page: u32) -> Result<PageEditInfo> {
        self.document.edit_page(page)
    }

    /// Editable objects on every page.
    ///
    /// # Errors
    /// Propagates the engine's edit-page errors.
    pub fn pages(&self) -> Result<Vec<PageEditInfo>> {
        self.document.all_edit_pages()
    }

    /// Whether there are unsaved changes.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Monotonically changing identifier for the in-memory document state.
    ///
    /// Background saves capture this value and may clear the dirty marker
    /// only if the active session still has the same revision on completion.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Serialise the current working document for checkpoint verification or
    /// a headless preview. Does not touch disk.
    ///
    /// # Errors
    /// Unsupported-input category when serialisation fails.
    pub fn snapshot(&mut self) -> Result<Vec<u8>> {
        self.document.to_bytes()
    }

    /// Number of available undo checkpoints.
    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    /// Number of available redo checkpoints.
    #[must_use]
    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    /// Accumulated notices (font substitutions, scan guidance, limits).
    #[must_use]
    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    /// Clear displayed notices.
    pub fn clear_notices(&mut self) {
        self.notices.clear();
    }

    /// Mark the working copy as saved. Only called after an explicit save.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Immutable access to the working document for rendering and inspection.
    #[must_use]
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Apply one editing command, adding a checkpoint to the undo stack.
    ///
    /// # Errors
    /// Propagates validation and engine errors; on error the session is
    /// unchanged.
    pub fn apply(&mut self, command: &EditCommand) -> Result<EditOutcome> {
        let (outcome, transaction) = apply_command(&mut self.document, command)?;
        self.push_undo(transaction);
        self.dirty = true;
        self.revision = self.revision.saturating_add(1);
        for notice in outcome.notices() {
            if !self.notices.contains(&notice) {
                self.notices.push(notice);
            }
        }
        Ok(outcome)
    }

    fn push_undo(&mut self, transaction: EditTransaction) {
        if transaction.is_empty() {
            return;
        }
        self.undo.push(transaction);
        if self.undo.len() > MAX_EDIT_HISTORY {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Undo the last command.
    ///
    /// # Errors
    /// Unsupported-input error when a checkpoint cannot be reverted, or a
    /// usage error when there is nothing to undo.
    pub fn undo(&mut self) -> Result<()> {
        let transaction = self
            .undo
            .pop()
            .ok_or_else(|| usage("there is nothing to undo"))?;
        self.document.revert_transaction(&transaction)?;
        self.redo.push(transaction);
        self.dirty = true;
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Redo the last undone command.
    ///
    /// # Errors
    /// Unsupported-input error when a checkpoint cannot be reapplied, or a
    /// usage error when there is nothing to redo.
    pub fn redo(&mut self) -> Result<()> {
        let transaction = self
            .redo
            .pop()
            .ok_or_else(|| usage("there is nothing to redo"))?;
        self.document.apply_transaction(&transaction)?;
        self.undo.push(transaction);
        if self.undo.len() > MAX_EDIT_HISTORY {
            self.undo.remove(0);
        }
        self.dirty = true;
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Save a copy to `path`. Existing targets are refused unless `overwrite`
    /// is true. The original input is never touched by this call.
    ///
    /// # Errors
    /// Usage error when `path` is the source but overwrite was not explicitly
    /// requested; output-collision or I/O error from the atomic writer.
    pub fn save_as(&mut self, path: &Path, overwrite: bool) -> Result<SaveOutcome> {
        let options = if overwrite {
            WriteOptions::new().overwrite()
        } else {
            WriteOptions::new()
        };
        self.save_as_with_options(path, &options)
    }

    /// Save using explicit atomic-writer options.
    ///
    /// This is also useful to frontends that need to propagate write policy
    /// or cancellation/fault-injection settings without bypassing the
    /// session's dirty-state and warning handling.
    ///
    /// # Errors
    /// Usage error when `path` is the source but overwrite was not explicitly
    /// requested; output-collision or I/O error from the atomic writer.
    pub fn save_as_with_options(
        &mut self,
        path: &Path,
        options: &WriteOptions,
    ) -> Result<SaveOutcome> {
        self.save_as_with_options_and_check(path, options, || Ok(()))
    }

    /// Save using explicit atomic-writer options and a final pre-commit
    /// cancellation or policy check.
    ///
    /// # Errors
    /// Usage error when `path` is the source but overwrite was not explicitly
    /// requested; an error returned by `before_commit`; or an output/I/O error
    /// from the atomic writer.
    pub fn save_as_with_options_and_check<F>(
        &mut self,
        path: &Path,
        options: &WriteOptions,
        before_commit: F,
    ) -> Result<SaveOutcome>
    where
        F: FnOnce() -> Result<()>,
    {
        if same_path(path, &self.source) && !options.overwrite {
            return Err(usage(
                "saving over the input requires explicit overwrite confirmation",
            ));
        }
        let summary = self
            .document
            .save_as_with_check(path, options, before_commit)?;
        let bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        self.finish_save(path, bytes, summary.warnings)
    }

    /// Explicitly overwrite the input file. `confirmed` must be true.
    ///
    /// # Errors
    /// Usage error when confirmation is missing; I/O error from the atomic
    /// writer.
    pub fn save_overwrite(&mut self, confirmed: bool) -> Result<SaveOutcome> {
        if !confirmed {
            return Err(usage(
                "overwriting the input requires explicit confirmation",
            ));
        }
        let path = self.source.clone();
        let summary = self
            .document
            .save_as(&path, &WriteOptions::new().overwrite())?;
        let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        self.finish_save(&path, bytes, summary.warnings)
    }

    #[allow(clippy::unnecessary_wraps, reason = "uniform save-call interface")]
    fn finish_save(
        &mut self,
        path: &Path,
        bytes: u64,
        mut warnings: Vec<String>,
    ) -> Result<SaveOutcome> {
        if self.was_encrypted {
            warnings.push(
                "the source document was encrypted; this saved copy is not encrypted".to_owned(),
            );
        }
        warnings.extend(self.loss_report());
        warnings.sort();
        warnings.dedup();
        self.dirty = false;
        Ok(SaveOutcome {
            path: path.to_path_buf(),
            warnings,
            bytes,
        })
    }

    /// Compare the current feature inventory with the one captured at open and
    /// report anything that an edit could not preserve.
    #[must_use]
    pub fn loss_report(&self) -> Vec<String> {
        let now = self.document.inspect();
        let mut out = Vec::new();
        let base = &self.baseline;
        if now.outlines.len() < base.outlines.len() {
            out.push(format!(
                "{} outline entry(ies) were not preserved",
                base.outlines.len() - now.outlines.len()
            ));
        }
        if now.annotations.len() < base.annotations.len() {
            out.push(format!(
                "{} annotation(s) were not preserved",
                base.annotations.len() - now.annotations.len()
            ));
        }
        if now.form_fields.len() < base.form_fields.len() {
            out.push(format!(
                "{} form field(s) were not preserved",
                base.form_fields.len() - now.form_fields.len()
            ));
        }
        if now.embedded_files.len() < base.embedded_files.len() {
            out.push(format!(
                "{} embedded file(s) were not preserved",
                base.embedded_files.len() - now.embedded_files.len()
            ));
        }
        if base.metadata.title.is_some() && now.metadata.title.is_none() {
            out.push("the document title was not preserved".to_owned());
        }
        out
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return a == b;
    }
    a == b
}
