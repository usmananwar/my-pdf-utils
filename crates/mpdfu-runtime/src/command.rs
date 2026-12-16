//! Domain-owned CLI command contract shared by domains and frontends.
//!
//! This module is the seam that lets a feature domain own its CLI verbs
//! without depending on the CLI frontend crate. The layering rules forbid
//! domain crates from depending on a frontend, so the handler types live
//! here, in the lowest crate:
//!
//! - [`OperationContext`] carries the global CLI options (output
//!   directory, overwrite, dry-run, confirmation, JSON mode, verbosity,
//!   deterministic mode, and the resolved password) plus helpers built on
//!   the [`crate::naming`] and [`crate::atomic_io`] APIs.
//! - [`CommandInvocation`] is one handler call: the verb, the remaining
//!   verb-specific arguments (global flags already removed by the CLI
//!   parser), and the [`OperationContext`].
//! - [`CommandOutcome`] is what a handler returns on success: the inputs
//!   and outputs it used, warnings, a one-line summary, human-readable
//!   detail for text mode, and structured `data` for JSON mode. Handlers
//!   never print to stdout themselves; the frontend renders the outcome.
//! - [`VerbHandler`] binds a verb name to its handler function. A domain
//!   publishes a `HANDLERS` table in its own `src/cli.rs` module; the CLI
//!   frontend aggregates one table per domain, so adding or implementing
//!   a verb inside an existing domain needs no edit to another domain and
//!   no new dispatch match in the frontend.
//!
//! Failures are returned as [`MpdfuError`] values, whose category selects
//! the documented process exit code (`2` usage, `3` input unavailable,
//! `4` password, `5` unsupported input, `6` output collision, and so on).
//! A verb that is registered but not yet implemented must return
//! [`not_implemented_usage`] (exit `2`): a clear, user-facing "not
//! implemented yet" outcome, not a panic and not the internal-error
//! mapping of [`crate::not_implemented`].
//!
//! Passwords reach handlers only as a redacted
//! [`crate::key_store::Secret`] inside the context; call
//! [`OperationContext::password_text`] at the point of use and never log
//! the result.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::atomic_io::{WriteOptions, write_atomic_with};
use crate::key_store::Secret;
use crate::naming::{NamingOptions, Operation, ensure_writable, plan};
use crate::{MpdfuError, Result};

/// Exit code reported for a registered-but-unimplemented verb (usage).
pub const UNIMPLEMENTED_EXIT_CODE: u8 = 2;

/// Fixed PDF date string used instead of a clock timestamp when
/// deterministic mode is on (`D:20000101000000Z`).
pub const DETERMINISTIC_PDF_TIMESTAMP: &str = "D:20000101000000Z";

/// Global options handed to every command handler.
///
/// The CLI parser fills this from the global flags; handlers read the
/// fields (or use the helpers) instead of re-parsing global flags.
#[derive(Debug, Clone, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is an independent global flag for one invocation"
)]
pub struct OperationContext {
    /// Output directory override (`--out-dir`); `None` means beside the
    /// input, per the runtime naming policy.
    pub out_dir: Option<PathBuf>,
    /// Allow replacing an existing output file (`--overwrite`).
    pub overwrite: bool,
    /// Plan only: report planned outputs and write nothing (`--dry-run`).
    pub dry_run: bool,
    /// Suppress confirmation prompts (`--yes`). This never authorises
    /// overwriting an existing file on its own (that is `--overwrite`)
    /// and never permits silent mutation of an input file.
    pub yes: bool,
    /// Emit the structured JSON envelope instead of human text (`--json`).
    pub json: bool,
    /// Suppress progress and warning chatter on stderr (`--quiet`).
    pub quiet: bool,
    /// Emit extra diagnostics on stderr (`--verbose`).
    pub verbose: bool,
    /// Normalise timestamps and other varying metadata (`--deterministic`).
    pub deterministic: bool,
    /// Resolved document password, already redacted in `Debug` output.
    /// `None` when no source supplied one; the engine then reports the
    /// password-required error for protected inputs.
    pub password: Option<Secret>,
}

impl OperationContext {
    /// A context with every flag off and no password (the test default).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The resolved password as text, for handing to the engine.
    ///
    /// Returns `None` when no password was supplied or the supplied bytes
    /// are not valid UTF-8 text. Never log the returned value.
    #[must_use]
    pub fn password_text(&self) -> Option<String> {
        let secret = self.password.as_ref()?;
        String::from_utf8(secret.expose().to_vec()).ok()
    }

    /// Whether any password source supplied a password.
    #[must_use]
    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }

    /// Naming options mirroring `--out-dir` and `--overwrite`.
    #[must_use]
    pub fn naming_options(&self) -> NamingOptions {
        let mut options = NamingOptions::new();
        if let Some(dir) = &self.out_dir {
            options.out_dir = Some(dir.clone());
        }
        options.overwrite = self.overwrite;
        options
    }

    /// Plan the deterministic output path for `input` and `operation`,
    /// honouring `--out-dir` and the collision policy.
    ///
    /// # Errors
    /// Maps to exit `6` when the planned output already exists and
    /// `--overwrite` was not given, and to exit `2` when no output name
    /// can be derived from the input.
    pub fn plan_output(&self, input: &Path, operation: &Operation) -> Result<PathBuf> {
        plan(input, operation, &self.naming_options())
    }

    /// Apply the collision policy to an explicit `path` a handler chose.
    ///
    /// # Errors
    /// Maps to exit `6` when `path` exists and `--overwrite` was not
    /// given.
    pub fn ensure_output_writable(&self, path: &Path) -> Result<PathBuf> {
        ensure_writable(path, self.overwrite)
    }

    /// Refuse an output path that is the input file itself.
    ///
    /// Inputs are never mutated silently: `--yes` and `--overwrite` do
    /// not bypass this check. Both a lexical path comparison and, when
    /// both files exist, a canonicalised comparison are applied.
    ///
    /// # Errors
    /// Maps to exit `2` (usage) when input and output name the same file.
    pub fn ensure_output_not_input(&self, input: &Path, output: &Path) -> Result<()> {
        ensure_output_not_input(input, output)
    }

    /// Write `bytes` to `path` through the runtime atomic-write API.
    ///
    /// In dry-run mode nothing is written and the outcome is
    /// [`WriteOutcome::DryRunSkipped`]; callers that want collision
    /// reporting during a dry run should plan first with
    /// [`OperationContext::plan_output`] or
    /// [`OperationContext::ensure_output_writable`], which check the
    /// collision policy in both modes.
    ///
    /// # Errors
    /// Maps to exit `6` when the target exists and `--overwrite` was not
    /// given, and to exit `9` for underlying I/O failures.
    pub fn write_output(&self, path: &Path, bytes: &[u8]) -> Result<WriteOutcome> {
        if self.dry_run {
            return Ok(WriteOutcome::DryRunSkipped);
        }
        let options = if self.overwrite {
            WriteOptions::default().overwrite()
        } else {
            WriteOptions::default()
        };
        write_atomic_with(path, bytes, &options)?;
        Ok(WriteOutcome::Written)
    }

    /// Timestamp to stamp into outputs: the fixed
    /// [`DETERMINISTIC_PDF_TIMESTAMP`] in deterministic mode, otherwise
    /// `None` (the caller/engine applies its usual clock behaviour).
    #[must_use]
    pub fn deterministic_timestamp(&self) -> Option<&'static str> {
        if self.deterministic {
            Some(DETERMINISTIC_PDF_TIMESTAMP)
        } else {
            None
        }
    }
}

/// Outcome of [`OperationContext::write_output`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteOutcome {
    /// The bytes were written atomically.
    Written,
    /// Dry-run mode: nothing was written.
    DryRunSkipped,
}

impl WriteOutcome {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::DryRunSkipped => "dry-run",
        }
    }
}

/// Refuse an output path that is the input file itself (see
/// [`OperationContext::ensure_output_not_input`]).
///
/// # Errors
/// Maps to exit `2` (usage) when input and output name the same file.
pub fn ensure_output_not_input(input: &Path, output: &Path) -> Result<()> {
    let same = input == output || same_existing_file(input, output);
    if same {
        return Err(MpdfuError::usage(format!(
            "output '{}' must differ from input '{}'; refusing to modify an input file",
            output.display(),
            input.display()
        )));
    }
    Ok(())
}

fn same_existing_file(input: &Path, output: &Path) -> bool {
    let Ok(input_meta) = std::fs::metadata(input) else {
        return false;
    };
    let Ok(output_meta) = std::fs::metadata(output) else {
        return false;
    };
    if !input_meta.is_file() || !output_meta.is_file() {
        return false;
    }
    match (std::fs::canonicalize(input), std::fs::canonicalize(output)) {
        (Ok(input_canonical), Ok(output_canonical)) => input_canonical == output_canonical,
        _ => false,
    }
}

/// One handler invocation: the verb, its remaining arguments, and the
/// shared operation context.
#[derive(Debug, Clone)]
pub struct CommandInvocation {
    /// Verb being run (for example `merge`).
    pub verb: String,
    /// Verb-specific arguments after global-flag extraction. Global flag
    /// names are reserved and never appear here; handlers parse the rest
    /// (positionals and their own flags) themselves. A `--` terminator
    /// token, when present after the verb, is preserved: tokens after
    /// it are positionals even when they look like flags.
    pub args: Vec<String>,
    /// Global options for this run.
    pub context: OperationContext,
}

impl CommandInvocation {
    /// Build an invocation for `verb` with already-extracted `args`.
    #[must_use]
    pub fn new(verb: impl Into<String>, args: Vec<String>, context: OperationContext) -> Self {
        Self {
            verb: verb.into(),
            args,
            context,
        }
    }
}

/// A successful handler result, rendered by the frontend.
///
/// `summary` is the one-line human result, `detail` is the longer
/// human-readable report for text mode (empty when the summary is the
/// whole report), and `data` is the structured result object embedded
/// in the JSON envelope (`null` when absent).
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    /// Input paths the handler used, in use order.
    pub inputs: Vec<PathBuf>,
    /// Output paths the handler wrote (or, in dry-run mode, planned).
    pub outputs: Vec<PathBuf>,
    /// Non-fatal warnings to show/emit alongside the result.
    pub warnings: Vec<String>,
    /// One-line human-readable summary of the result.
    pub summary: String,
    /// Longer human-readable report for text mode; may be empty.
    pub detail: String,
    /// Structured result object for JSON mode, or `None` for `null`.
    pub data: Option<Value>,
}

impl CommandOutcome {
    /// An outcome with only a one-line summary.
    #[must_use]
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            inputs: Vec::new(),
            outputs: Vec::new(),
            warnings: Vec::new(),
            summary: summary.into(),
            detail: String::new(),
            data: None,
        }
    }

    /// Record the input paths used.
    #[must_use]
    pub fn inputs(mut self, inputs: Vec<PathBuf>) -> Self {
        self.inputs = inputs;
        self
    }

    /// Record the output paths written or planned.
    #[must_use]
    pub fn outputs(mut self, outputs: Vec<PathBuf>) -> Self {
        self.outputs = outputs;
        self
    }

    /// Append one warning.
    #[must_use]
    pub fn warning(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }

    /// Set the long-form human report for text mode.
    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    /// Set the structured result object for JSON mode.
    #[must_use]
    pub fn data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Handler function signature every domain verb implements.
pub type CommandFn = fn(&CommandInvocation) -> Result<CommandOutcome>;

/// One verb binding published by a domain in its `HANDLERS` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerbHandler {
    /// Verb name, matching the domain's [`crate::registry::CommandSpec`].
    pub verb: &'static str,
    /// Argument placeholder for help text (for example `<INPUT>` for
    /// `inspect`, `[ARGS]...` for verbs whose flags are still to come).
    pub usage: &'static str,
    /// The handler entry point the frontend dispatches to.
    pub handler: CommandFn,
}

/// The uniform "not implemented yet" error for a registered stub verb.
///
/// Maps to exit `2` ([`UNIMPLEMENTED_EXIT_CODE`]): the verb exists in
/// the grammar and help, but this build has no behaviour behind it yet.
///
/// # Errors
/// Always an error; this helper only constructs it.
#[must_use]
pub fn not_implemented_usage(verb: &str) -> MpdfuError {
    MpdfuError::usage(format!(
        "command '{verb}' is not implemented yet in this build"
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        CommandInvocation, CommandOutcome, DETERMINISTIC_PDF_TIMESTAMP, OperationContext,
        VerbHandler, WriteOutcome, ensure_output_not_input, not_implemented_usage,
    };
    use crate::key_store::Secret;
    use crate::naming::Operation;
    use std::path::{Path, PathBuf};

    fn stub_handler(invocation: &CommandInvocation) -> crate::Result<CommandOutcome> {
        Err(not_implemented_usage(&invocation.verb))
    }

    #[test]
    fn unimplemented_verbs_map_to_usage_exit_two() {
        let err = not_implemented_usage("merge");
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("not implemented yet"));
        assert!(err.to_string().contains("merge"));
        let handler = VerbHandler {
            verb: "merge",
            usage: "[ARGS]...",
            handler: stub_handler,
        };
        let invocation = CommandInvocation::new("merge", Vec::new(), OperationContext::new());
        let result = (handler.handler)(&invocation);
        assert!(result.is_err());
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 2);
        }
    }

    #[test]
    fn password_is_redacted_and_roundtrips_as_text() {
        let mut context = OperationContext::new();
        context.password = Some(Secret::from_text("hunter2-sentinel"));
        let rendered = format!("{context:?}");
        assert!(!rendered.contains("hunter2-sentinel"));
        assert_eq!(context.password_text().as_deref(), Some("hunter2-sentinel"));
        assert!(context.has_password());
        let empty = OperationContext::new();
        assert_eq!(empty.password_text(), None);
        assert!(!empty.has_password());
    }

    #[test]
    fn dry_run_writes_nothing_and_reports_it() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("out.pdf");
        let context = OperationContext {
            dry_run: true,
            ..OperationContext::new()
        };
        assert_eq!(
            context.write_output(&target, b"bytes")?,
            WriteOutcome::DryRunSkipped
        );
        assert!(!target.exists());
        let context = OperationContext::new();
        assert_eq!(
            context.write_output(&target, b"bytes")?,
            WriteOutcome::Written
        );
        assert_eq!(std::fs::read(&target)?, b"bytes");
        Ok(())
    }

    #[test]
    fn collision_is_refused_without_overwrite_and_allowed_with_it()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("report.pdf");
        std::fs::write(&input, b"%PDF-old")?;
        let existing = dir.path().join("report-rotate.pdf");
        std::fs::write(&existing, b"old output")?;

        let context = OperationContext::new();
        let refused = context.plan_output(&input, &Operation::Rotate);
        assert!(refused.is_err());
        if let Err(err) = refused {
            assert_eq!(err.exit_code(), 6);
        }
        // Collision refusal leaves the existing file unchanged.
        assert_eq!(std::fs::read(&existing)?, b"old output");

        let overwriting = OperationContext {
            overwrite: true,
            ..OperationContext::new()
        };
        assert_eq!(
            overwriting.plan_output(&input, &Operation::Rotate)?,
            existing
        );
        Ok(())
    }

    #[test]
    fn out_dir_relocates_planned_outputs() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = Path::new("/in/report.pdf");
        let out_dir = dir.path().to_path_buf();
        let context = OperationContext {
            out_dir: Some(out_dir.clone()),
            ..OperationContext::new()
        };
        assert_eq!(
            context.plan_output(input, &Operation::Compress)?,
            out_dir.join("report-compress.pdf")
        );
        Ok(())
    }

    #[test]
    fn output_must_not_be_the_input_file() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("report.pdf");
        std::fs::write(&input, b"%PDF")?;
        // Even with overwrite and yes, the input itself is refused (exit 2).
        let context = OperationContext {
            overwrite: true,
            yes: true,
            ..OperationContext::new()
        };
        let refused = context.ensure_output_not_input(&input, &input);
        assert!(refused.is_err());
        if let Err(err) = refused {
            assert_eq!(err.exit_code(), 2);
        }
        assert!(ensure_output_not_input(&input, &dir.path().join("other.pdf")).is_ok());
        assert_eq!(std::fs::read(&input)?, b"%PDF");
        Ok(())
    }

    #[test]
    fn deterministic_timestamp_is_fixed_only_in_deterministic_mode() {
        let context = OperationContext {
            deterministic: true,
            ..OperationContext::new()
        };
        assert_eq!(
            context.deterministic_timestamp(),
            Some(DETERMINISTIC_PDF_TIMESTAMP)
        );
        assert_eq!(OperationContext::new().deterministic_timestamp(), None);
    }

    #[test]
    fn outcome_builders_record_fields() {
        let outcome = CommandOutcome::new("done")
            .inputs(vec![PathBuf::from("/in/a.pdf")])
            .outputs(vec![PathBuf::from("/out/a.pdf")])
            .warning("a warning")
            .detail("long report")
            .data(serde_json::json!({"pages": 2}));
        assert_eq!(outcome.summary, "done");
        assert_eq!(outcome.detail, "long report");
        assert_eq!(outcome.warnings, vec!["a warning".to_owned()]);
        assert_eq!(outcome.data, Some(serde_json::json!({"pages": 2})));
    }
}
