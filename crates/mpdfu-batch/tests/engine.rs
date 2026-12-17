//! Engine policy tests with injected, deterministic item operations.
//!
//! These tests verify the runner/frontend-independent rules: continue and
//! stop policies, atomic placement, fault injection on a third of the items,
//! cancellation, deterministic naming, dirty-run cleanup, and report
//! contents. Every assertion is grounded in real files and the returned
//! report; no operation is simulated by a fake result without file state.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mpdfu_batch::engine::{BatchObserver, NoopObserver, run_batch};
use mpdfu_batch::report::BatchReport;
use mpdfu_batch::runner::{CancelFlag, ExecutorOutcome, ItemRequest, MockExecutor};
use mpdfu_batch::spec::{BatchItem, BatchJobSpec, ItemStatus};
use mpdfu_runtime::Result;

fn spec(count: usize, stop_on_error: bool) -> BatchJobSpec {
    let mut spec = BatchJobSpec::new("rotate");
    for index in 0..count {
        spec.items
            .push(BatchItem::single(format!("input-{index}.pdf")));
    }
    spec.stop_on_error = stop_on_error;
    spec
}

fn write_staged(request: &ItemRequest<'_>, name: &str) -> PathBuf {
    let path = request.staging_dir.join(name);
    let _written = std::fs::write(&path, b"%PDF-1.7 injected");
    path
}

#[test]
fn faults_on_thirty_percent_of_items_leave_no_partial_outputs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let mut job = spec(20, false);
    job.out_dir = Some(out.clone());
    let fail: HashSet<usize> = (0..20).filter(|index| index % 3 == 0).collect();
    assert!(
        fail.len() * 10 >= 20 * 3,
        "at least 30% of items must be faulted"
    );
    let work_dirs: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&work_dirs);
    let executor = MockExecutor::new(move |request, _cancel, _tick| {
        if let Some(parent) = request.staging_dir.parent() {
            if let Ok(mut dirs) = recorder.lock() {
                if !dirs.contains(&parent.to_path_buf()) {
                    dirs.push(parent.to_path_buf());
                }
            }
        }
        if fail.contains(&request.index) {
            // Simulate a fault after a partial file was staged: the engine
            // must remove it and commit nothing for this item.
            let _partial = write_staged(request, "partial.pdf");
            ExecutorOutcome::failed("injected fault at output placement", Some(9))
        } else {
            let path = write_staged(request, "result.pdf");
            ExecutorOutcome::ok(vec![path])
        }
    });
    let report = run_batch(&job, &executor, &mut NoopObserver, &CancelFlag::new(), &[])?;
    assert_eq!(report.summary.total, 20);
    assert_eq!(report.summary.ok, 14);
    assert_eq!(report.summary.failed, 6);
    let committed: Vec<PathBuf> = std::fs::read_dir(&out)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    assert_eq!(committed.len(), 14, "failed items must leave zero files");
    for path in &committed {
        assert_eq!(std::fs::read(path)?, b"%PDF-1.7 injected");
        assert!(!path.to_string_lossy().contains("partial"));
    }
    let observed_dirs = work_dirs
        .lock()
        .map(|dirs| dirs.clone())
        .unwrap_or_default();
    assert!(!observed_dirs.is_empty());
    for work_dir in &observed_dirs {
        assert!(
            !work_dir.exists(),
            "scratch dir was not removed: {}",
            work_dir.display()
        );
    }
    Ok(())
}

#[test]
fn cancellation_keeps_completed_outputs_and_removes_in_flight_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let mut job = spec(8, false);
    job.out_dir = Some(out.clone());
    let executor = MockExecutor::new(|request, cancel, tick| {
        let path = write_staged(request, "done.pdf");
        if request.index <= 2 {
            return ExecutorOutcome::ok(vec![path]);
        }
        // Deterministic cancellation: the in-flight item stages a file and
        // then requests/acknowledges cancellation itself, so this test does
        // not depend on runner speed or a timing thread.
        tick();
        cancel.request();
        cancel.acknowledge();
        ExecutorOutcome::cancelled()
    });
    let cancel = CancelFlag::new();
    let started = Instant::now();
    let report = run_batch(&job, &executor, &mut NoopObserver, &cancel, &[])?;
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "stop took {elapsed:?}");
    assert!(cancel.is_acknowledged());
    assert!(report.cancelled);
    assert_eq!(report.summary.ok, 2);
    assert_eq!(
        std::fs::read_dir(&out)?.count(),
        2,
        "only completed items remain"
    );
    assert_eq!(report.items[3].status, ItemStatus::Cancelled);
    for (index, item) in report.items.iter().enumerate() {
        let declared_inputs: Vec<String> = job.items[index]
            .inputs
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(item.inputs, declared_inputs, "item {} inputs", index + 1);
        if index >= 2 {
            assert_eq!(item.status, ItemStatus::Cancelled);
            assert!(item.outputs.is_empty());
            assert!(item.error.is_none());
            if index >= 3 {
                assert_eq!(item.duration_ms, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn stop_on_error_leaves_later_items_untouched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let job = spec(6, true);
    let mut job = job;
    job.out_dir = Some(out.clone());
    let executor = MockExecutor::new(|request, _cancel, _tick| {
        if request.index == 2 {
            ExecutorOutcome::failed("usage failure", Some(2))
        } else {
            let path = write_staged(request, "ok.pdf");
            ExecutorOutcome::ok(vec![path])
        }
    });
    let report = run_batch(&job, &executor, &mut NoopObserver, &CancelFlag::new(), &[])?;
    assert_eq!(report.items[0].status, ItemStatus::Ok);
    assert_eq!(report.items[1].status, ItemStatus::Failed);
    assert_eq!(report.items[2].status, ItemStatus::Cancelled);
    for (index, item) in report.items.iter().enumerate() {
        let declared_inputs: Vec<String> = job.items[index]
            .inputs
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(item.inputs, declared_inputs, "item {} inputs", index + 1);
        if index >= 2 {
            assert_eq!(item.status, ItemStatus::Cancelled);
            assert!(item.outputs.is_empty());
            assert_eq!(item.duration_ms, 0);
            assert!(item.error.is_none());
        }
    }
    assert!(report.items[1].error.is_some());
    assert!(report.items[0].error.is_none());
    assert_eq!(report.summary.ok, 1);
    assert_eq!(std::fs::read_dir(&out)?.count(), 1);
    Ok(())
}

#[test]
fn pre_cancelled_run_reports_each_declared_input_without_running_items() -> Result<()> {
    let mut job = BatchJobSpec::new("merge");
    for index in 0..4 {
        job.items.push(BatchItem {
            inputs: vec![
                PathBuf::from(format!("input-{index}-a.pdf")),
                PathBuf::from(format!("input-{index}-b.pdf")),
            ],
        });
    }
    let cancel = CancelFlag::new();
    cancel.request();
    let executor_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&executor_calls);
    let executor = MockExecutor::new(move |_request, _cancel, _tick| {
        calls.fetch_add(1, Ordering::Relaxed);
        ExecutorOutcome::failed("executor unexpectedly ran", Some(9))
    });

    let report = run_batch(&job, &executor, &mut NoopObserver, &cancel, &[])?;

    assert!(report.cancelled);
    assert_eq!(executor_calls.load(Ordering::Relaxed), 0);
    assert_eq!(report.items.len(), job.items.len());
    for (index, item) in report.items.iter().enumerate() {
        let declared_inputs: Vec<String> = job.items[index]
            .inputs
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(item.inputs, declared_inputs, "item {} inputs", index + 1);
        assert_eq!(item.status, ItemStatus::Cancelled);
        assert!(item.outputs.is_empty());
        assert_eq!(item.duration_ms, 0);
        assert!(item.error.is_none());
    }
    Ok(())
}

#[test]
fn cancellation_requested_after_last_item_keeps_completed_report_records() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut job = spec(2, false);
    job.out_dir = Some(dir.path().join("out"));
    let executor = MockExecutor::new(|request, cancel, _tick| {
        let path = write_staged(request, "done.pdf");
        if request.index == 2 {
            cancel.request();
        }
        ExecutorOutcome::ok(vec![path])
    });

    let report = run_batch(&job, &executor, &mut NoopObserver, &CancelFlag::new(), &[])?;

    assert!(report.cancelled);
    assert_eq!(report.items.len(), job.items.len());
    for (index, item) in report.items.iter().enumerate() {
        let declared_inputs: Vec<String> = job.items[index]
            .inputs
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(item.inputs, declared_inputs, "item {} inputs", index + 1);
        assert_eq!(item.status, ItemStatus::Ok);
        assert_eq!(item.outputs.len(), 1);
        assert!(item.error.is_none());
    }
    Ok(())
}

#[derive(Default)]
struct Ticks {
    count: Arc<AtomicUsize>,
    finished: Arc<Mutex<Vec<ItemStatus>>>,
    total: Arc<AtomicUsize>,
}

impl BatchObserver for Ticks {
    fn item_started(&mut self, _index: usize, _total: usize, _input: &str) {}
    fn item_finished(&mut self, _index: usize, _total: usize, status: ItemStatus) {
        if let Ok(mut statuses) = self.finished.lock() {
            statuses.push(status);
        }
    }
    fn tick(&mut self, _done: usize, _total: usize) {
        self.count.fetch_add(1, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(10));
    }
    fn cancelled(&mut self) {}
    fn report(&mut self, report: &BatchReport) {
        self.total.store(report.summary.total, Ordering::Relaxed);
    }
}

#[test]
fn progress_ticks_are_delivered_during_long_items() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut job = spec(3, false);
    job.out_dir = Some(dir.path().join("out"));
    let executor = MockExecutor::new(|request, _cancel, tick| {
        for _ in 0..12 {
            tick();
        }
        let path = write_staged(request, "tick.pdf");
        ExecutorOutcome::ok(vec![path])
    });
    let mut observer = Ticks::default();
    let shares = (
        Arc::clone(&observer.count),
        Arc::clone(&observer.finished),
        Arc::clone(&observer.total),
    );
    let report = run_batch(&job, &executor, &mut observer, &CancelFlag::new(), &[])?;
    assert!(
        shares.0.load(Ordering::Relaxed) >= 36,
        "each long item must tick"
    );
    assert_eq!(
        shares.1.lock().map(|statuses| statuses.len()).unwrap_or(0),
        3
    );
    assert_eq!(shares.2.load(Ordering::Relaxed), 3);
    assert!(report.duration_ms < 5_000);
    Ok(())
}

#[test]
fn report_records_every_item_with_duration_and_status() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let report_path = dir.path().join("report.json");
    let mut job = spec(4, false);
    job.out_dir = Some(dir.path().join("out"));
    job.report = Some(mpdfu_batch::spec::ReportSpec {
        path: report_path.clone(),
        format: mpdfu_batch::spec::ReportFormat::Json,
    });
    let executor = MockExecutor::new(|request, _cancel, _tick| {
        if request.index == 2 {
            ExecutorOutcome::failed("bad option", Some(2))
        } else {
            let path = write_staged(request, "record.pdf");
            ExecutorOutcome::ok(vec![path])
        }
    });
    let report = run_batch(&job, &executor, &mut NoopObserver, &CancelFlag::new(), &[])?;
    let report_text = std::fs::read_to_string(&report_path)?;
    let written: serde_json::Value = serde_json::from_str(&report_text)
        .map_err(|err| mpdfu_runtime::MpdfuError::internal(err.to_string()))?;
    assert_eq!(written, report.to_json_value());
    assert_eq!(report.items.len(), 4);
    for (index, item) in report.items.iter().enumerate() {
        let declared_inputs: Vec<String> = job.items[index]
            .inputs
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(item.inputs, declared_inputs, "item {} inputs", index + 1);
        assert!(item.duration_ms <= report.duration_ms);
        assert!(item.status.is_terminal());
        assert_eq!(item.inputs.len(), 1);
        if item.status == ItemStatus::Failed {
            assert!(item.outputs.is_empty());
            assert!(item.error.is_some());
        } else {
            assert!(item.error.is_none());
            assert_eq!(item.outputs.len(), 1);
        }
    }
    assert!(written["items"][1]["error"].as_str().is_some());
    Ok(())
}

#[test]
fn outputs_without_output_directory_use_first_inputs_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let first_input_dir = dir.path().join("first");
    let second_input_dir = dir.path().join("second");
    std::fs::create_dir_all(&first_input_dir)?;
    std::fs::create_dir_all(&second_input_dir)?;
    let mut job = BatchJobSpec::new("rotate");
    job.items
        .push(BatchItem::single(first_input_dir.join("one.pdf")));
    job.items
        .push(BatchItem::single(second_input_dir.join("two.pdf")));
    let executor = MockExecutor::new(|request, _cancel, _tick| {
        let path = write_staged(request, "result.pdf");
        ExecutorOutcome::ok(vec![path])
    });

    let report = run_batch(&job, &executor, &mut NoopObserver, &CancelFlag::new(), &[])?;

    assert_eq!(report.items.len(), 2);
    for item in &report.items {
        let output = PathBuf::from(&item.outputs[0]);
        assert_eq!(output.parent(), Some(first_input_dir.as_path()));
    }
    assert_eq!(
        PathBuf::from(&report.items[0].outputs[0]).file_name(),
        Some(std::ffi::OsStr::new("001_result.pdf"))
    );
    assert_eq!(
        PathBuf::from(&report.items[1].outputs[0]).file_name(),
        Some(std::ffi::OsStr::new("002_result.pdf"))
    );
    Ok(())
}
