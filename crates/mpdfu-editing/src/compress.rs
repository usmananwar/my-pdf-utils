//! Compression job shared by the CLI and GUI.
//!
//! Both frontends build the same [`CompressJob`], so identical settings
//! produce identical documents. The job opens the input through the engine,
//! applies a [`CompressionProfile`], and writes atomically to a planned
//! output. Inputs are never mutated and a cancelled run writes nothing.

use std::path::PathBuf;

use mpdfu_engine::{CompressionProfile, CompressionSummary, Document, compress_document};
use mpdfu_runtime::atomic_io::{FaultPlan, WriteOptions, write_atomic_with};
use mpdfu_runtime::command::DETERMINISTIC_PDF_TIMESTAMP;
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};
use serde_json::json;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// One compression request.
#[derive(Debug, Clone, PartialEq)]
pub struct CompressJob {
    /// Input document.
    pub input: PathBuf,
    /// Document password (`None` when the input is plain).
    pub password: Option<String>,
    /// Size/quality profile to apply.
    pub profile: CompressionProfile,
    /// Explicit output path, when the caller supplied one.
    pub output: Option<PathBuf>,
    /// Test-only write faults; always empty in production jobs.
    pub faults: FaultPlan,
}

impl CompressJob {
    /// A job for `input` with the given profile.
    #[must_use]
    pub fn new(input: PathBuf, profile: CompressionProfile) -> Self {
        Self {
            input,
            password: None,
            profile,
            output: None,
            faults: FaultPlan::default(),
        }
    }

    /// Validate the request before any work starts.
    ///
    /// # Errors
    /// Usage error when the profile is invalid or no input was supplied.
    pub fn validate(&self) -> Result<()> {
        if self.input.as_os_str().is_empty() {
            return Err(usage("compress: an input document is required"));
        }
        if let CompressionProfile::Custom { dpi, quality } = self.profile {
            if !(24..=1200).contains(&dpi) || !(10..=100).contains(&quality) {
                return Err(usage(
                    "compress: custom requires dpi 24..=1200 and quality 10..=100",
                ));
            }
        }
        Ok(())
    }
}

/// Progress/cancellation sink for a compression run.
pub trait CompressObserver {
    /// Report progress in `done` of `total` steps.
    fn progress(&mut self, done: u32, total: u32);

    /// Whether the caller requested cancellation.
    fn is_cancelled(&self) -> bool;
}

/// Observer that never cancels and ignores progress (CLI and tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopCompressObserver;

impl CompressObserver for NoopCompressObserver {
    fn progress(&mut self, _done: u32, _total: u32) {}

    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Result of a compression run.
#[derive(Debug, Clone)]
pub struct CompressOutcome {
    /// Input path.
    pub input: PathBuf,
    /// Output path written or planned.
    pub output: PathBuf,
    /// True when nothing was written (`--dry-run`).
    pub planned: bool,
    /// Exact source size in bytes.
    pub source_bytes: u64,
    /// Exact output size in bytes (computed from the bytes written).
    pub output_bytes: u64,
    /// Signed byte delta.
    pub delta_bytes: i64,
    /// Output size as a fraction of the source size.
    pub ratio: f64,
    /// Page count (a profile never changes it).
    pub pages: u32,
    /// What the profile changed.
    pub report: CompressionSummary,
    /// Combined warnings.
    pub warnings: Vec<String>,
}

impl CompressOutcome {
    /// One-line human summary of this outcome.
    #[must_use]
    pub fn summary_text(&self) -> String {
        let planned = if self.planned {
            " (dry run; nothing written)"
        } else {
            ""
        };
        format!(
            "compressed {} ({}) from {} to {} bytes ({:+.1}%){planned}",
            self.input.display(),
            self.report.profile,
            self.source_bytes,
            self.output_bytes,
            (self.ratio - 1.0) * 100.0,
        )
    }

    /// Render this outcome as the CLI command outcome (including JSON data).
    #[must_use]
    pub fn to_command_outcome(&self) -> CommandOutcome {
        let data = json!({
            "profile": self.report.profile,
            "planned": self.planned,
            "input": self.input.to_string_lossy(),
            "output": self.output.to_string_lossy(),
            "source_bytes": self.source_bytes,
            "output_bytes": self.output_bytes,
            "delta_bytes": self.delta_bytes,
            "ratio": self.ratio,
            "pages": self.pages,
            "images_seen": self.report.images_seen,
            "images_downsampled": self.report.images_downsampled,
            "images_reencoded": self.report.images_reencoded,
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

/// Run a compression job.
///
/// # Errors
/// Usage errors for invalid settings, the runtime taxonomy for document
/// failures, the cancelled error (exit `8`) when the observer stops the run,
/// and output-collision (exit `6`) when the target exists without overwrite.
pub fn execute_compress(
    job: &CompressJob,
    context: &OperationContext,
    observer: &mut dyn CompressObserver,
) -> Result<CompressOutcome> {
    job.validate()?;
    observer.progress(0, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("compress operation"));
    }
    let source_bytes = std::fs::metadata(&job.input)
        .map_err(|err| MpdfuError::input_io(&job.input, &err))?
        .len();
    let password = job.password.clone().or_else(|| context.password_text());
    let mut document = Document::open(&job.input, password.as_deref())?;
    observer.progress(1, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("compress operation"));
    }

    let output = match &job.output {
        Some(path) => {
            context.ensure_output_not_input(&job.input, path)?;
            context.ensure_output_writable(path)?
        }
        None => context.plan_output(&job.input, &Operation::Compress)?,
    };
    context.ensure_output_not_input(&job.input, &output)?;

    let summary = compress_document(&mut document, &job.profile)?;
    let pages = document.page_count();
    observer.progress(2, 4);
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("compress operation"));
    }
    if context.deterministic {
        document.normalize_timestamps(DETERMINISTIC_PDF_TIMESTAMP)?;
    }
    // Serialise exactly once: the reported size is the size of the bytes we
    // write, so it matches the actual file byte-for-byte.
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
        return Err(MpdfuError::cancelled("compress operation"));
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
            "the source document was encrypted; this compressed copy is not encrypted".to_owned(),
        );
    }
    observer.progress(4, 4);
    Ok(CompressOutcome {
        input: job.input.clone(),
        output,
        planned,
        source_bytes,
        output_bytes,
        delta_bytes,
        ratio,
        pages,
        report: summary,
        warnings,
    })
}
