//! Redaction job shared by the CLI and GUI.
//!
//! This is the destructive counterpart of [`crate::compress`]: it applies
//! true removal through the engine and writes only to a planned output.
//! A run needs explicit confirmation (`--yes` in the CLI, the confirmation
//! checkbox in the GUI) unless it is a dry run.

use std::path::PathBuf;

use mpdfu_engine::{Document, RedactionRect, RedactionSpec, RedactionSummary, redact_document};
use mpdfu_runtime::atomic_io::{FaultPlan, WriteOptions, write_atomic_with};
use mpdfu_runtime::command::DETERMINISTIC_PDF_TIMESTAMP;
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};
use serde_json::json;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// One redaction request.
#[derive(Debug, Clone, PartialEq)]
pub struct RedactJob {
    /// Input document.
    pub input: PathBuf,
    /// Document password (`None` when the input is plain).
    pub password: Option<String>,
    /// Rectangles to remove.
    pub rects: Vec<RedactionRect>,
    /// Rasterisation DPI for affected pages.
    pub dpi: f64,
    /// Explicit output path, when the caller supplied one.
    pub output: Option<PathBuf>,
    /// Explicit destructive-action confirmation (GUI checkbox / CLI `--yes`).
    pub confirmed: bool,
    /// Test-only write faults; always empty in production jobs.
    pub faults: FaultPlan,
}

impl RedactJob {
    /// A job with the default rasterisation DPI.
    #[must_use]
    pub fn new(input: PathBuf, rects: Vec<RedactionRect>) -> Self {
        Self {
            input,
            password: None,
            rects,
            dpi: 240.0,
            output: None,
            confirmed: false,
            faults: FaultPlan::default(),
        }
    }

    /// Validate the request before any work starts.
    ///
    /// # Errors
    /// Usage error for no input, no rectangles, an invalid DPI, or missing
    /// confirmation (dry runs are always allowed).
    pub fn validate(&self, context: &OperationContext) -> Result<()> {
        if self.input.as_os_str().is_empty() {
            return Err(usage("redact: an input document is required"));
        }
        if self.rects.is_empty() {
            return Err(usage(
                "redact: at least one rectangle is required (repeat --rect PAGE,X,Y,W,H)",
            ));
        }
        if !self.dpi.is_finite() || !(24.0..=600.0).contains(&self.dpi) {
            return Err(usage(
                "redact: dpi must be a finite number between 24 and 600",
            ));
        }
        if !self.confirmed && !context.yes && !context.dry_run {
            return Err(usage(
                "redact permanently removes content; confirm with --yes (or the GUI checkbox), or use --dry-run to preview",
            ));
        }
        Ok(())
    }
}

/// Progress/cancellation sink for a redaction run.
pub trait RedactObserver {
    /// Report progress in `done` of `total` steps.
    fn progress(&mut self, done: u32, total: u32);

    /// Whether the caller requested cancellation.
    fn is_cancelled(&self) -> bool;
}

/// Observer that never cancels and ignores progress (CLI and tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopRedactObserver;

impl RedactObserver for NoopRedactObserver {
    fn progress(&mut self, _done: u32, _total: u32) {}

    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Result of a redaction run.
#[derive(Debug, Clone)]
pub struct RedactOutcome {
    /// Input path.
    pub input: PathBuf,
    /// Output path written or planned.
    pub output: PathBuf,
    /// True when nothing was written (`--dry-run`).
    pub planned: bool,
    /// Exact source size in bytes.
    pub source_bytes: u64,
    /// Exact output size in bytes.
    pub output_bytes: u64,
    /// Signed byte delta.
    pub delta_bytes: i64,
    /// Output size as a fraction of the source size.
    pub ratio: f64,
    /// What was removed.
    pub report: RedactionSummary,
    /// Combined warnings.
    pub warnings: Vec<String>,
}

impl RedactOutcome {
    /// One-line human summary of this outcome.
    #[must_use]
    pub fn summary_text(&self) -> String {
        let planned = if self.planned {
            " (dry run; nothing written)"
        } else {
            ""
        };
        format!(
            "redacted {} rectangle(s) on {} page(s) in {}{planned}",
            self.report.rectangles,
            self.report.pages_redacted.len(),
            self.input.display(),
        )
    }

    /// Render this outcome as the CLI command outcome (including JSON data).
    #[must_use]
    pub fn to_command_outcome(&self) -> CommandOutcome {
        let data = json!({
            "planned": self.planned,
            "input": self.input.to_string_lossy(),
            "output": self.output.to_string_lossy(),
            "source_bytes": self.source_bytes,
            "output_bytes": self.output_bytes,
            "delta_bytes": self.delta_bytes,
            "ratio": self.ratio,
            "pages_redacted": self.report.pages_redacted,
            "rectangles": self.report.rectangles,
            "annotations_removed": self.report.annotations_removed,
            "attachments_removed": self.report.attachments_removed,
            "metadata_entries_removed": self.report.metadata_entries_removed,
            "objects_removed": self.report.objects_removed,
            "warnings": self.warnings,
        });
        let summary = self.summary_text();
        let mut outcome = CommandOutcome::new(summary)
            .inputs(vec![self.input.clone()])
            .outputs(vec![self.output.clone()])
            .data(data);
        for warning in &self.warnings {
            outcome = outcome.warning(warning.clone());
        }
        outcome
    }
}

/// Run a redaction job.
///
/// # Errors
/// Usage errors for invalid settings or missing confirmation, the runtime
/// taxonomy for document failures, the cancelled error (exit `8`) when the
/// observer stops the run, and output-collision (exit `6`) when the target
/// exists without overwrite.
pub fn execute_redact(
    job: &RedactJob,
    context: &OperationContext,
    observer: &mut dyn RedactObserver,
) -> Result<RedactOutcome> {
    job.validate(context)?;
    observer.progress(0, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("redact operation"));
    }
    let source_bytes = std::fs::metadata(&job.input)
        .map_err(|err| MpdfuError::input_io(&job.input, &err))?
        .len();
    let password = job.password.clone().or_else(|| context.password_text());
    let mut document = Document::open(&job.input, password.as_deref())?;
    observer.progress(1, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("redact operation"));
    }
    let output = match &job.output {
        Some(path) => {
            context.ensure_output_not_input(&job.input, path)?;
            context.ensure_output_writable(path)?
        }
        None => context.plan_output(&job.input, &Operation::Redact)?,
    };
    context.ensure_output_not_input(&job.input, &output)?;

    let spec = RedactionSpec::new(job.rects.clone()).with_dpi(job.dpi);
    let summary = redact_document(&mut document, &spec)?;
    observer.progress(2, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("redact operation"));
    }
    if context.deterministic {
        document.normalize_timestamps(DETERMINISTIC_PDF_TIMESTAMP)?;
    }
    let bytes = document.to_bytes()?;
    let output_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let delta_bytes = i64::try_from(output_bytes)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(source_bytes).unwrap_or(i64::MAX));
    #[allow(
        clippy::cast_precision_loss,
        reason = "byte counts far below 2^53 convert exactly to f64"
    )]
    let ratio = if source_bytes == 0 {
        1.0
    } else {
        output_bytes as f64 / source_bytes as f64
    };
    observer.progress(3, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("redact operation"));
    }
    let planned = if context.dry_run {
        true
    } else {
        let mut options = if context.overwrite {
            WriteOptions::default().overwrite()
        } else {
            WriteOptions::default()
        };
        options.faults = job.faults.clone();
        write_atomic_with(&output, &bytes, &options)?;
        false
    };
    let mut warnings = summary.warnings.clone();
    if document.was_encrypted() {
        warnings.push(
            "the source document was encrypted; this redacted copy is not encrypted".to_owned(),
        );
    }
    observer.progress(4, 4);
    Ok(RedactOutcome {
        input: job.input.clone(),
        output,
        planned,
        source_bytes,
        output_bytes,
        delta_bytes,
        ratio,
        report: summary,
        warnings,
    })
}
