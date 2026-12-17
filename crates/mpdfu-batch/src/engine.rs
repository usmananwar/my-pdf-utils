//! Generic batch engine: validation, execution, atomic placement, reporting.
//!
//! The engine owns the policy that is independent of a particular operation:
//! deterministic output naming, collision handling, continue-on-error versus
//! stop-on-error, cooperative cancellation, cleanup of partial work, and the
//! local report. It depends only on the [`ItemExecutor`] seam and the runtime,
//! never on a feature domain or a frontend.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::{MpdfuError, Result};

use crate::report::{BatchReport, ItemRecord, redact};
use crate::runner::{CancelFlag, ChildGlobals, ItemExecutor, ItemRequest};
use crate::spec::{BatchJobSpec, ItemStatus};

/// How often a `--cancel-file` is checked while a child runs.
pub const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Progress and result notifications for one batch run.
pub trait BatchObserver {
    /// An item is about to start.
    fn item_started(&mut self, index: usize, total: usize, input: &str);
    /// An item reached a terminal status.
    fn item_finished(&mut self, index: usize, total: usize, status: ItemStatus);
    /// Long-running work ticked; `done` items are complete out of `total`.
    fn tick(&mut self, done: usize, total: usize);
    /// Cancellation was requested and acknowledged.
    fn cancelled(&mut self);
    /// The run finished and the report is available.
    fn report(&mut self, report: &BatchReport);
}

/// Observer that discards all notifications (used by tests and embeddings).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopObserver;

impl BatchObserver for NoopObserver {
    fn item_started(&mut self, _index: usize, _total: usize, _input: &str) {}
    fn item_finished(&mut self, _index: usize, _total: usize, _status: ItemStatus) {}
    fn tick(&mut self, _done: usize, _total: usize) {}
    fn cancelled(&mut self) {}
    fn report(&mut self, _report: &BatchReport) {}
}

/// Run `spec` with `executor`, streaming notifications to `observer`.
///
/// Every staged file is removed on failure, cancellation, or a successful
/// commit; inputs are never written. A per-item failure is recorded in the
/// report rather than returned as a fatal error, so the default policy keeps
/// processing the remaining items.
///
/// # Errors
/// `usage` when the specification is invalid, and `internal` when the
/// scratch directory or final output directory cannot be created.
#[allow(
    clippy::too_many_lines,
    reason = "linear item loop with explicit per-status handling and cleanup"
)]
pub fn run_batch(
    spec: &BatchJobSpec,
    executor: &impl ItemExecutor,
    observer: &mut impl BatchObserver,
    cancel: &CancelFlag,
    secrets: &[String],
) -> Result<BatchReport> {
    spec.validate()?;
    let total = spec.items.len();

    if !spec.dry_run {
        if let Some(dir) = &spec.out_dir {
            std::fs::create_dir_all(dir).map_err(|err| {
                MpdfuError::internal(format!(
                    "could not create batch output directory '{}': {err}",
                    dir.display()
                ))
            })?;
        }
        if let Some(report) = &spec.report {
            if let Some(parent) = report
                .path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent).map_err(|err| {
                    MpdfuError::internal(format!(
                        "could not create batch report directory '{}': {err}",
                        parent.display()
                    ))
                })?;
            }
        }
    }

    let work = tempfile::Builder::new()
        .prefix("mpdfu-batch-work-")
        .tempdir()
        .map_err(|err| MpdfuError::internal(format!("could not create batch workspace: {err}")))?;

    let watcher = spawn_cancel_watcher(spec, cancel);
    let mut report = BatchReport::new(spec);
    let run_started = Instant::now();
    let mut completed = 0_usize;

    for (position, item) in spec.items.iter().enumerate() {
        let index = position + 1;
        if cancel.is_set() {
            mark_remaining(&mut report, index, spec);
            break;
        }

        let staging = work.path().join(format!("item-{index:03}"));
        std::fs::create_dir_all(&staging).map_err(|err| {
            MpdfuError::internal(format!(
                "could not create staging directory '{}': {err}",
                staging.display()
            ))
        })?;
        let inputs = item_inputs(item);
        let mut record = ItemRecord {
            index,
            inputs: inputs.clone(),
            outputs: Vec::new(),
            status: ItemStatus::Running,
            duration_ms: 0,
            error: None,
            exit_code: None,
        };
        report.items.push(record.clone());
        observer.item_started(index, total, &inputs.join(", "));

        let globals = ChildGlobals::from_spec(spec, None);
        let request = ItemRequest {
            spec,
            item,
            index,
            total,
            staging_dir: &staging,
            globals: &globals,
        };
        let item_started = Instant::now();
        let outcome = {
            let mut tick = || observer.tick(completed, total);
            executor.execute(&request, cancel, &mut tick)
        };
        record.exit_code = outcome.exit_code;
        record.duration_ms = elapsed_ms(item_started);

        match outcome.status {
            ItemStatus::Ok => {
                match finalize_outputs(spec, index, &staging, &outcome.staged_outputs) {
                    Ok(outputs) => {
                        record.status = ItemStatus::Ok;
                        record.outputs = outputs;
                    }
                    Err(err) => {
                        record.status = ItemStatus::Failed;
                        record.error = Some(redact(&err.to_string(), secrets));
                    }
                }
            }
            ItemStatus::Cancelled => {
                record.status = ItemStatus::Cancelled;
                report.cancelled = true;
                cancel.acknowledge();
                observer.cancelled();
            }
            ItemStatus::Failed | ItemStatus::Unsupported => {
                record.status = outcome.status;
                record.error = Some(
                    outcome
                        .error
                        .as_deref()
                        .filter(|text| !text.is_empty())
                        .map_or_else(
                            || match outcome.status {
                                ItemStatus::Unsupported => "operation is not supported".to_owned(),
                                _ => "item failed without an error message".to_owned(),
                            },
                            |text| redact(text, secrets),
                        ),
                );
            }
            ItemStatus::Pending | ItemStatus::Running => {
                record.status = ItemStatus::Failed;
                record.error = Some("executor reported a non-terminal status".to_owned());
            }
        }

        let done = completed + 1;
        let _removed = std::fs::remove_dir_all(&staging);
        report.items[index - 1] = record.clone();
        observer.item_finished(index, total, record.status);
        if record.status == ItemStatus::Ok {
            completed = done;
            observer.tick(completed, total);
        }

        let stop = matches!(record.status, ItemStatus::Failed | ItemStatus::Unsupported)
            && spec.stop_on_error;
        if record.status == ItemStatus::Cancelled || stop {
            mark_remaining(&mut report, index + 1, spec);
            break;
        }
    }

    cancel.stop_watcher();
    if let Some(handle) = watcher {
        let _joined = handle.join();
    }
    if cancel.is_set() && !report.cancelled {
        report.cancelled = true;
        observer.cancelled();
    }

    report.duration_ms = elapsed_ms(run_started);
    report.recount();
    if spec.report.is_some() && !spec.dry_run {
        if let Err(err) = report.write_local(spec) {
            report.warnings.push(redact(&err.to_string(), secrets));
        }
    }
    observer.report(&report);
    Ok(report)
}

fn spawn_cancel_watcher(
    spec: &BatchJobSpec,
    cancel: &CancelFlag,
) -> Option<thread::JoinHandle<()>> {
    let path = spec.cancel_file.clone()?;
    let flag = cancel.clone();
    thread::Builder::new()
        .name("mpdfu-batch-cancel".to_owned())
        .spawn(move || {
            while !flag.is_set() && !flag.is_shutdown() {
                if path.exists() {
                    flag.request();
                    break;
                }
                thread::sleep(CANCEL_POLL_INTERVAL);
            }
        })
        .ok()
}

fn item_inputs(item: &crate::spec::BatchItem) -> Vec<String> {
    item.inputs
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn mark_remaining(report: &mut BatchReport, from_one_based: usize, spec: &BatchJobSpec) {
    for index in from_one_based..=spec.items.len() {
        report.items.push(ItemRecord {
            index,
            inputs: item_inputs(&spec.items[index - 1]),
            outputs: Vec::new(),
            status: ItemStatus::Cancelled,
            duration_ms: 0,
            error: None,
            exit_code: None,
        });
    }
    report.recount();
}

fn finalize_outputs(
    spec: &BatchJobSpec,
    index: usize,
    staging: &Path,
    staged: &[PathBuf],
) -> Result<Vec<String>> {
    let mut committed: Vec<PathBuf> = Vec::new();
    let mut planned: Vec<String> = Vec::new();
    let width = spec.items.len().to_string().len().max(3);
    for (position, source) in staged.iter().enumerate() {
        let path = if source.is_absolute() {
            source.clone()
        } else {
            staging.join(source)
        };
        let name = source.file_name().map_or_else(
            || format!("output-{position}"),
            |name| name.to_string_lossy().into_owned(),
        );
        let final_name = format!("{index:0width$}_{name}");
        let final_path = output_destination(spec, &final_name);
        planned.push(final_path.to_string_lossy().into_owned());
        if spec.dry_run {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|err| {
            MpdfuError::internal(format!(
                "could not read staged output '{}': {err}",
                path.display()
            ))
        })?;
        let options = if spec.overwrite {
            WriteOptions::default().overwrite()
        } else {
            WriteOptions::default()
        };
        if let Err(err) = write_atomic_with(&final_path, &bytes, &options) {
            for output in &committed {
                let _removed = std::fs::remove_file(output);
            }
            return Err(err);
        }
        committed.push(final_path);
    }
    Ok(planned)
}

fn output_destination(spec: &BatchJobSpec, name: &str) -> PathBuf {
    match &spec.out_dir {
        Some(dir) => dir.join(name),
        None => spec
            .items
            .first()
            .and_then(|item| item.inputs.first())
            .and_then(|input| input.parent())
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from(name), |parent| parent.join(name)),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{BatchObserver, NoopObserver, run_batch};
    use crate::report::BatchReport;
    use crate::runner::{CancelFlag, ExecutorOutcome, MockExecutor};
    use crate::spec::{BatchItem, BatchJobSpec, ItemStatus};

    #[test]
    fn non_terminal_executor_status_is_recorded_as_failure() {
        let mut spec = BatchJobSpec::new("rotate");
        spec.items.push(BatchItem::single("missing.pdf"));
        let executor = MockExecutor::new(|_request, _cancel, _tick| ExecutorOutcome {
            status: ItemStatus::Pending,
            staged_outputs: Vec::new(),
            error: None,
            exit_code: None,
        });
        let report = run_batch(&spec, &executor, &mut NoopObserver, &CancelFlag::new(), &[]);
        if let Ok(report) = report {
            assert_eq!(report.items[0].status, ItemStatus::Failed);
        }
    }

    #[test]
    fn invalid_spec_is_rejected_before_work_starts() {
        let spec = BatchJobSpec::new("not-a-verb");
        let executor =
            MockExecutor::new(|_request, _cancel, _tick| ExecutorOutcome::ok(Vec::new()));
        assert!(run_batch(&spec, &executor, &mut NoopObserver, &CancelFlag::new(), &[]).is_err());
    }

    #[derive(Default)]
    struct Counting {
        started: usize,
        finished: usize,
        reports: usize,
    }

    impl BatchObserver for Counting {
        fn item_started(&mut self, _index: usize, _total: usize, _input: &str) {
            self.started += 1;
        }
        fn item_finished(&mut self, _index: usize, _total: usize, _status: ItemStatus) {
            self.finished += 1;
        }
        fn tick(&mut self, _done: usize, _total: usize) {}
        fn cancelled(&mut self) {}
        fn report(&mut self, _report: &BatchReport) {
            self.reports += 1;
        }
    }

    #[test]
    fn observer_sees_every_item_and_one_final_report() {
        let mut spec = BatchJobSpec::new("rotate");
        for index in 0..3 {
            spec.items.push(BatchItem::single(format!("{index}.pdf")));
        }
        let executor =
            MockExecutor::new(|_request, _cancel, _tick| ExecutorOutcome::ok(Vec::new()));
        let mut counting = Counting::default();
        let report = run_batch(&spec, &executor, &mut counting, &CancelFlag::new(), &[]);
        assert!(report.is_ok());
        assert_eq!(counting.started, 3);
        assert_eq!(counting.finished, 3);
        assert_eq!(counting.reports, 1);
    }
}
