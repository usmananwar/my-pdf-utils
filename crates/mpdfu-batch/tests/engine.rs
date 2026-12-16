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
        // The in-flight item staged a file but was cancelled before commit.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) {
            tick();
            if cancel.is_set() {
                cancel.acknowledge();
                return ExecutorOutcome::cancelled();
            }
            thread::sleep(Duration::from_millis(5));
        }
        ExecutorOutcome::failed("cancellation was not observed", Some(9))
    });
    let cancel = CancelFlag::new();
    let watcher_flag = cancel.clone();
    let watcher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(80));
        watcher_flag.request();
    });
    let started = Instant::now();
    let report = run_batch(&job, &executor, &mut NoopObserver, &cancel, &[])?;
    let elapsed = started.elapsed();
    let _joined = watcher.join();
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
    assert!(
        report.items[3]
            .error
            .as_deref()
            .is_some_and(|text| text.contains("not run"))
    );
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
    assert_eq!(report.summary.ok, 1);
    assert_eq!(std::fs::read_dir(&out)?.count(), 1);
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
    for item in &report.items {
        assert!(item.duration_ms <= report.duration_ms);
        assert!(item.status.is_terminal());
        assert_eq!(item.inputs.len(), 1);
    }
    assert!(written["items"][1]["error"].as_str().is_some());
    Ok(())
}
