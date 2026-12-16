//! Local batch reports and secret-safe text rendering.
//!
//! A [`BatchReport`] is written only to a caller-chosen local path through
//! the runtime atomic-write API. It records every item's input, output(s),
//! duration, status and error text, plus the non-secret job settings and
//! summary counts. Argument *values* are never recorded, and every error
//! string is redacted against the supplied secrets before it reaches a
//! report or a log line.

use std::path::Path;

use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

use crate::spec::{BatchJobSpec, ItemStatus, ReportFormat};

/// Version of the committed batch report schema.
pub const BATCH_REPORT_SCHEMA_VERSION: u32 = 1;

/// Replacement text for a redacted secret.
pub const REDACTED: &str = "[redacted]";

/// One item's recorded outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRecord {
    /// One-based position in the job.
    pub index: usize,
    /// Input paths, in child-argument order.
    pub inputs: Vec<String>,
    /// Committed output paths (empty on failure, cancellation, or dry run
    /// where only planned names are recorded).
    pub outputs: Vec<String>,
    /// Final item status.
    pub status: ItemStatus,
    /// Wall-clock milliseconds spent on this item.
    pub duration_ms: u64,
    /// Redacted error text, when the item did not succeed.
    pub error: Option<String>,
    /// Child process exit code, when a child was started.
    pub exit_code: Option<u8>,
}

/// Non-secret job settings captured in the report.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean mirrors one independent batch flag recorded in the report"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchSettingsRecord {
    /// Verb applied to every item.
    pub verb: String,
    /// Number of declared items.
    pub item_count: usize,
    /// Number of argv template tokens (values are never recorded).
    pub argument_token_count: usize,
    /// Final output directory, when set.
    pub out_dir: Option<String>,
    /// Whether overwriting was allowed.
    pub overwrite: bool,
    /// Whether this was a planning-only run.
    pub dry_run: bool,
    /// Whether the job stopped on the first failure.
    pub stop_on_error: bool,
    /// Report format in use.
    pub report_format: String,
    /// Whether child outputs used fixed timestamps.
    pub deterministic: bool,
}

/// Summary counts for a finished batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BatchSummary {
    /// Items declared in the job.
    pub total: usize,
    /// Items whose outputs were committed.
    pub ok: usize,
    /// Items that failed for an actionable reason.
    pub failed: usize,
    /// Items whose verb is not implemented in this build.
    pub unsupported: usize,
    /// Items cancelled or left unrun after a stop/cancel.
    pub cancelled: usize,
    /// Items never started (present only when a run was interrupted).
    pub pending: usize,
}

impl BatchSummary {
    /// Whether every declared item succeeded.
    #[must_use]
    pub fn all_ok(self) -> bool {
        self.total > 0 && self.ok == self.total
    }

    /// Number of items that did not succeed.
    #[must_use]
    pub fn unsuccessful(self) -> usize {
        self.failed.saturating_add(self.unsupported)
    }
}

/// Complete, locally written report for one batch run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchReport {
    /// Schema version for forward-compatible readers.
    pub schema_version: u32,
    /// Non-secret settings.
    pub settings: BatchSettingsRecord,
    /// Per-item records in processing order.
    pub items: Vec<ItemRecord>,
    /// Aggregated counts.
    pub summary: BatchSummary,
    /// Whether cancellation was requested during the run.
    pub cancelled: bool,
    /// Non-fatal warnings (for example a report write failure).
    pub warnings: Vec<String>,
    /// Total wall-clock milliseconds for the run.
    pub duration_ms: u64,
}

impl BatchReport {
    /// Start an empty report from `spec`.
    #[must_use]
    pub fn new(spec: &BatchJobSpec) -> Self {
        Self {
            schema_version: BATCH_REPORT_SCHEMA_VERSION,
            settings: BatchSettingsRecord {
                verb: spec.verb.clone(),
                item_count: spec.items.len(),
                argument_token_count: spec.arg_template.len(),
                out_dir: spec.out_dir.as_deref().map(path_text),
                overwrite: spec.overwrite,
                dry_run: spec.dry_run,
                stop_on_error: spec.stop_on_error,
                report_format: spec.report.as_ref().map_or_else(
                    || "json".to_owned(),
                    |report| report.format.as_str().to_owned(),
                ),
                deterministic: spec.deterministic,
            },
            items: Vec::new(),
            summary: BatchSummary {
                total: spec.items.len(),
                ..BatchSummary::default()
            },
            cancelled: false,
            warnings: Vec::new(),
            duration_ms: 0,
        }
    }

    /// Recompute summary counts from the item records.
    pub fn recount(&mut self) {
        let mut summary = BatchSummary {
            total: self.items.len(),
            ..BatchSummary::default()
        };
        for item in &self.items {
            match item.status {
                ItemStatus::Ok => summary.ok += 1,
                ItemStatus::Failed => summary.failed += 1,
                ItemStatus::Unsupported => summary.unsupported += 1,
                ItemStatus::Cancelled => summary.cancelled += 1,
                ItemStatus::Pending | ItemStatus::Running => summary.pending += 1,
            }
        }
        self.summary = summary;
    }

    /// Structured value embedded in the CLI JSON envelope.
    #[must_use]
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Short one-line summary for human output.
    #[must_use]
    pub fn one_line(&self) -> String {
        format!(
            "batch '{verb}': {ok} ok, {failed} failed, {unsupported} unsupported, {cancelled} cancelled of {total}",
            verb = self.settings.verb,
            ok = self.summary.ok,
            failed = self.summary.failed,
            unsupported = self.summary.unsupported,
            cancelled = self.summary.cancelled,
            total = self.summary.total,
        )
    }

    /// Full human-readable summary for text mode and `text` reports.
    #[must_use]
    pub fn human_text(&self) -> String {
        let mut lines = vec![self.one_line()];
        for item in &self.items {
            lines.push(format!(
                "{:>4}. [{status}] {input}{error}",
                item.index,
                status = item.status.as_str(),
                input = item.inputs.join(", "),
                error = item
                    .error
                    .as_ref()
                    .map_or_else(String::new, |text| format!(" - {text}")),
            ));
            for output in &item.outputs {
                lines.push(format!("       -> {output}"));
            }
        }
        for warning in &self.warnings {
            lines.push(format!("warning: {warning}"));
        }
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    /// Write this report to the path declared in `spec`, atomically.
    ///
    /// In dry-run mode nothing is written. A failure is returned so the
    /// engine can record it as a warning without discarding the run result.
    ///
    /// # Errors
    /// `usage` when no report path was configured, `internal` when the byte
    /// conversion or atomic write fails.
    pub fn write_local(&self, spec: &BatchJobSpec) -> Result<()> {
        let Some(report_spec) = &spec.report else {
            return Err(MpdfuError::usage("no batch report path was configured"));
        };
        if spec.dry_run {
            return Ok(());
        }
        let bytes = match report_spec.format {
            ReportFormat::Json => format!(
                "{}\n",
                serde_json::to_string_pretty(self).map_err(|err| MpdfuError::internal(format!(
                    "could not serialise batch report: {err}"
                )),)?
            ),
            ReportFormat::Text => self.human_text(),
        };
        write_atomic_with(
            &report_spec.path,
            bytes.as_bytes(),
            &WriteOptions::default(),
        )
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Replace every occurrence of a known secret with [`REDACTED`].
///
/// Empty values are ignored (an empty password is not a meaningful
/// sentinel and replacing it would corrupt every message).
#[must_use]
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut result = text.to_owned();
    for secret in secrets {
        if secret.is_empty() || !result.contains(secret.as_str()) {
            continue;
        }
        result = result.replace(secret.as_str(), REDACTED);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{BatchReport, REDACTED, redact};
    use crate::spec::BatchJobSpec;

    #[test]
    fn redaction_removes_sentinel_values() {
        let text = "password hunter2-sentinel failed for hunter2-sentinel";
        let cleaned = redact(text, &["hunter2-sentinel".to_owned(), String::new()]);
        assert!(!cleaned.contains("hunter2-sentinel"));
        assert_eq!(cleaned.matches(REDACTED).count(), 2);
    }

    #[test]
    fn report_counts_and_human_text_cover_every_item() {
        let spec = BatchJobSpec::new("rotate");
        let mut report = BatchReport::new(&spec);
        report.warnings.push("a warning".to_owned());
        let text = report.human_text();
        assert!(text.contains("0 failed"));
        assert!(text.contains("warning: a warning"));
        let value = report.to_json_value();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["summary"]["total"], 0);
    }
}
