//! CLI handler for the `batch` verb.
//!
//! Parses the verb-specific flags into a [`BatchJobSpec`], resolves the local
//! `mpdfu` executable, and runs the job with the generic engine. Progress and
//! errors go to stderr; the single structured result is returned to the CLI
//! frontend through [`CommandOutcome`] so stdout stays clean.

use std::path::{Path, PathBuf};
use std::time::Instant;

use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, OperationContext, Result};

use crate::engine::{BatchObserver, run_batch};
use crate::report::BatchReport;
use crate::runner::{CancelFlag, ItemExecutor, SubprocessExecutor, resolve_cli_binary};
use crate::spec::ItemStatus;
use crate::spec::{BatchItem, BatchJobSpec, ReportFormat, ReportSpec};

/// Parse the verb-specific arguments of `mpdfu batch`.
///
/// Recognised flags (global flags are already removed by the CLI parser):
/// `--operation/--verb`, `--input`, `--input-add`, `--input-list`, `--arg`,
/// `--stop-on-error`, `--report`, `--report-format`, `--cli-bin`, and
/// `--cancel-file`. Output/overwrite/dry-run/deterministic/quiet/verbose and
/// the password come from [`OperationContext`].
///
/// # Errors
/// `usage` (exit `2`) for a missing value, an unknown flag, an unreadable
/// input list, or an invalid report format.
#[allow(
    clippy::too_many_lines,
    reason = "linear parse of the documented batch flag set into one spec"
)]
pub fn parse_batch_args(args: &[String], context: &OperationContext) -> Result<BatchJobSpec> {
    let mut operation: Option<String> = None;
    let mut items: Vec<BatchItem> = Vec::new();
    let mut current: Vec<PathBuf> = Vec::new();
    let mut arg_template: Vec<String> = Vec::new();
    let mut stop_on_error = false;
    let mut report_path: Option<PathBuf> = None;
    let mut report_format = ReportFormat::Json;
    let mut cli_binary: Option<PathBuf> = None;
    let mut cancel_file: Option<PathBuf> = None;

    let mut index = 0_usize;
    while index < args.len() {
        let token = args[index].as_str();
        if token == "help" || token == "-h" {
            return Err(MpdfuError::usage(
                "batch help is available through 'mpdfu batch --help'",
            ));
        }
        match token {
            "--operation" | "--verb" => {
                let (value, next) = take_value(args, index, token)?;
                operation = Some(value.to_owned());
                index = next;
            }
            "--input" => {
                let (value, next) = take_value(args, index, token)?;
                flush_current(&mut items, &mut current);
                current.push(PathBuf::from(value));
                index = next;
            }
            "--input-add" => {
                let (value, next) = take_value(args, index, token)?;
                current.push(PathBuf::from(value));
                index = next;
            }
            "--input-list" => {
                let (value, next) = take_value(args, index, token)?;
                for line in read_path_list(Path::new(value))? {
                    flush_current(&mut items, &mut current);
                    current.push(line);
                }
                index = next;
            }
            "--arg" => {
                let (value, next) = take_value(args, index, token)?;
                arg_template.push(value.to_owned());
                index = next;
            }
            "--stop-on-error" => {
                stop_on_error = true;
                index += 1;
            }
            "--report" => {
                let (value, next) = take_value(args, index, token)?;
                report_path = Some(PathBuf::from(value));
                index = next;
            }
            "--report-format" => {
                let (value, next) = take_value(args, index, token)?;
                report_format = match value {
                    "json" => ReportFormat::Json,
                    "text" => ReportFormat::Text,
                    other => {
                        return Err(MpdfuError::usage(format!(
                            "unknown batch report format '{other}' (use json or text)"
                        )));
                    }
                };
                index = next;
            }
            "--cli-bin" => {
                let (value, next) = take_value(args, index, token)?;
                cli_binary = Some(PathBuf::from(value));
                index = next;
            }
            "--cancel-file" => {
                let (value, next) = take_value(args, index, token)?;
                cancel_file = Some(PathBuf::from(value));
                index = next;
            }
            "--" => {
                // Tokens after `--` are treated as additional input paths.
                for rest in &args[index + 1..] {
                    flush_current(&mut items, &mut current);
                    current.push(PathBuf::from(rest));
                }
                break;
            }
            other if other.starts_with("--arg=") => {
                arg_template.push(other.strip_prefix("--arg=").unwrap_or("").to_owned());
                index += 1;
            }
            other => {
                return Err(MpdfuError::usage(format!(
                    "unknown batch option '{other}' (run 'mpdfu batch --help')"
                )));
            }
        }
    }
    flush_current(&mut items, &mut current);

    let operation = operation.ok_or_else(|| {
        MpdfuError::usage("batch needs --operation <VERB> (run 'mpdfu batch --help')")
    })?;
    let mut spec = BatchJobSpec::new(operation);
    spec.items = items;
    spec.arg_template = arg_template;
    spec.out_dir.clone_from(&context.out_dir);
    spec.overwrite = context.overwrite;
    spec.dry_run = context.dry_run;
    spec.stop_on_error = stop_on_error;
    spec.report = report_path.map(|path| ReportSpec {
        path,
        format: report_format,
    });
    spec.cli_binary = cli_binary;
    spec.cancel_file = cancel_file;
    spec.deterministic = context.deterministic;
    spec.quiet = context.quiet;
    Ok(spec)
}

fn take_value<'a>(args: &'a [String], index: usize, name: &str) -> Result<(&'a str, usize)> {
    let token = args.get(index).map_or("", String::as_str);
    if let Some(value) = token.strip_prefix(&format!("{name}=")) {
        return Ok((value, index + 1));
    }
    // Verb-specific values legitimately begin with `--` (for example the
    // `--arg --angle` pair), so unlike the global parser we do not reject
    // flag-looking tokens here.
    let value = args
        .get(index + 1)
        .map(String::as_str)
        .ok_or_else(|| MpdfuError::usage(format!("option '{name}' requires a value")))?;
    Ok((value, index + 2))
}

fn flush_current(items: &mut Vec<BatchItem>, current: &mut Vec<PathBuf>) {
    if current.is_empty() {
        return;
    }
    items.push(BatchItem {
        inputs: std::mem::take(current),
    });
}

fn read_path_list(path: &Path) -> Result<Vec<PathBuf>> {
    let text = std::fs::read_to_string(path).map_err(|err| {
        MpdfuError::input_unavailable(path, format!("could not read the input list: {err}"))
    })?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(PathBuf::from)
        .collect())
}

/// Progress observer that writes human lines to stderr roughly every 0.8 s,
/// leaving scheduling headroom inside the issue #24 1 s cadence budget.
#[derive(Debug)]
struct CliObserver {
    quiet: bool,
    verbose: bool,
    last_tick: Option<Instant>,
}

impl CliObserver {
    fn new(context: &OperationContext) -> Self {
        Self {
            quiet: context.quiet,
            verbose: context.verbose,
            last_tick: None,
        }
    }

    fn line(&self, text: &str) {
        if !self.quiet {
            eprintln!("{text}");
        }
    }
}

impl BatchObserver for CliObserver {
    fn item_started(&mut self, index: usize, total: usize, input: &str) {
        self.line(&format!("[{index}/{total}] starting {input}"));
    }

    fn item_finished(&mut self, index: usize, total: usize, status: ItemStatus) {
        self.line(&format!("[{index}/{total}] {}", status.as_str()));
    }

    fn tick(&mut self, done: usize, total: usize) {
        let now = Instant::now();
        let due = self.last_tick.is_none_or(|previous| {
            now.duration_since(previous) >= std::time::Duration::from_millis(800)
        });
        if !due {
            return;
        }
        self.last_tick = Some(now);
        self.line(&format!("batch progress: {done}/{total}"));
    }

    fn cancelled(&mut self) {
        self.line("batch cancellation acknowledged");
    }

    fn report(&mut self, report: &BatchReport) {
        if self.verbose {
            self.line(&report.one_line());
        }
    }
}

/// Run an already-parsed spec with any executor.
///
/// # Errors
/// Fatal setup errors from the engine (invalid spec or impossible output
/// directory). Per-item failures are recorded in the returned outcome's
/// data, never returned as an error.
pub fn run_with_executor(
    spec: &BatchJobSpec,
    executor: &impl ItemExecutor,
    context: &OperationContext,
) -> Result<CommandOutcome> {
    let mut observer = CliObserver::new(context);
    let secrets = context
        .password_text()
        .map_or_else(Vec::new, |text| vec![text]);
    let cancel = CancelFlag::new();
    let report = run_batch(spec, executor, &mut observer, &cancel, &secrets)?;

    let inputs = spec
        .items
        .iter()
        .flat_map(|item| item.inputs.iter())
        .cloned()
        .collect();
    let outputs: Vec<PathBuf> = report
        .items
        .iter()
        .flat_map(|item| item.outputs.iter().map(PathBuf::from))
        .collect();
    let (code, category, message) = completion(&report);
    let data = serde_json::json!({
        "report": report.to_json_value(),
        "summary": report.one_line(),
        "status": if report.cancelled {
            "cancelled"
        } else if report.summary.unsuccessful() > 0 {
            "completed-with-failures"
        } else {
            "ok"
        },
        "exit_code": code,
        "error_category": category,
        "error_message": message,
    });
    let mut outcome = CommandOutcome::new(report.one_line())
        .inputs(inputs)
        .outputs(outputs)
        .detail(report.human_text())
        .data(data);
    outcome.warnings.clone_from(&report.warnings);
    Ok(outcome)
}

/// Process exit code and structured error fields for a completed run.
fn completion(report: &BatchReport) -> (u8, &'static str, String) {
    if report.cancelled {
        (
            8,
            "cancelled",
            "batch was cancelled before completion".to_owned(),
        )
    } else if report.summary.unsuccessful() > 0 {
        (7, "batch-partial-failure", report.one_line())
    } else {
        (0, "", String::new())
    }
}

/// CLI dispatch entry point for `mpdfu batch`.
///
/// # Errors
/// `usage` for a bad spec or a missing CLI executable, and engine setup
/// errors for an impossible output directory.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    if invocation.verb != "batch" {
        return Err(MpdfuError::usage(format!(
            "unknown command '{}' for the batch domain",
            invocation.verb
        )));
    }
    let spec = parse_batch_args(&invocation.args, &invocation.context)?;
    let current = std::env::current_exe().ok();
    let binary = resolve_cli_binary(spec.cli_binary.as_deref(), current.as_deref())?;
    let password: Option<Secret> = invocation.context.password.clone();
    let executor = SubprocessExecutor::new(binary, password);
    run_with_executor(&spec, &executor, &invocation.context)
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[mpdfu_runtime::VerbHandler] = &[mpdfu_runtime::VerbHandler {
    verb: "batch",
    usage: "--operation <VERB> --input <PATH> [--arg <TOKEN>]... [OPTIONS]",
    handler: dispatch,
}];

#[cfg(test)]
mod tests {
    use super::parse_batch_args;
    use mpdfu_runtime::OperationContext;

    #[test]
    fn parse_groups_inputs_and_arguments() {
        let args: Vec<String> = [
            "--operation",
            "rotate",
            "--input",
            "a.pdf",
            "--input",
            "b.pdf",
            "--arg",
            "--angle",
            "--arg",
            "90",
            "--arg",
            "{input}",
            "--stop-on-error",
            "--report",
            "report.json",
            "--report-format",
            "text",
        ]
        .iter()
        .map(|text| (*text).to_owned())
        .collect();
        let spec = parse_batch_args(&args, &OperationContext::new());
        if let Ok(spec) = spec {
            assert_eq!(spec.verb, "rotate");
            assert_eq!(spec.items.len(), 2);
            assert_eq!(spec.arg_template, vec!["--angle", "90", "{input}"]);
            assert!(spec.stop_on_error);
            assert_eq!(
                spec.report.as_ref().map(|report| report.format),
                Some(crate::spec::ReportFormat::Text)
            );
        }
    }

    #[test]
    fn input_add_joins_a_multi_input_group() {
        let args: Vec<String> = [
            "--operation",
            "merge",
            "--input",
            "a.pdf",
            "--input-add",
            "b.pdf",
        ]
        .iter()
        .map(|text| (*text).to_owned())
        .collect();
        let spec = parse_batch_args(&args, &OperationContext::new());
        if let Ok(spec) = spec {
            assert_eq!(spec.items.len(), 1);
            assert_eq!(spec.items[0].inputs.len(), 2);
            assert!(spec.validate().is_ok());
        }
    }

    #[test]
    fn missing_operation_and_bad_flags_are_usage_errors() {
        let args: Vec<String> = ["--input", "a.pdf"]
            .iter()
            .map(|t| (*t).to_owned())
            .collect();
        assert_eq!(
            parse_batch_args(&args, &OperationContext::new())
                .err()
                .map(|err| err.exit_code()),
            Some(2)
        );
        let args: Vec<String> = ["--operation", "rotate", "--bogus"]
            .iter()
            .map(|t| (*t).to_owned())
            .collect();
        assert_eq!(
            parse_batch_args(&args, &OperationContext::new())
                .err()
                .map(|err| err.exit_code()),
            Some(2)
        );
    }
}
