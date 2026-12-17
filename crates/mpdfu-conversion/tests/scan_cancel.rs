//! Active-job cancellation for scanner helpers.
//!
//! A fake `scanimage` starts, writes a marker and then sleeps. The observer
//! flips its cancel flag when the marker appears, which must kill the live
//! child, acknowledge within one second, and leave no output or temp files.

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mpdfu_conversion::scan::{ScanTask, run_scan};
use mpdfu_conversion::scanner::{CaptureObserver, CaptureSettings, SaneBackend};
use mpdfu_runtime::OperationContext;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const FAKE: &str = r#"
import os, sys, time
args = sys.argv[1:]
marker_arg = args[0] if args and not args[0].startswith('-') else ''
version_args = [a for a in args if a.startswith('-')]
if '--version' in version_args:
    print('fake scanimage 1.0')
elif '-L' in args:
    print("device `fake-scanner' is a local test scanner")
elif '-A' in args:
    print('--duplex')
else:
    marker = marker_arg
    with open(marker, 'w', encoding='utf-8') as handle:
        handle.write('started')
    time.sleep(20)
    with open(marker + '.finished', 'w', encoding='utf-8') as handle:
        handle.write('finished')
sys.exit(0)
"#;

struct CancellingObserver {
    marker: PathBuf,
    events: AtomicU32,
    started_at: Instant,
    cancel_observed_nanos: AtomicU64,
}

impl CaptureObserver for CancellingObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {
        self.events.fetch_add(1, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        if self.marker.is_file() {
            let elapsed = u64::try_from(self.started_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let _ = self.cancel_observed_nanos.compare_exchange(
                0,
                elapsed.max(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            true
        } else {
            false
        }
    }
}

fn scan_temp_paths() -> TestResult<Vec<PathBuf>> {
    let prefix = format!("mpdfu-scan-pages-{}-", std::process::id());
    let helper_prefix = format!("mpdfu-scan-helper-{}-", std::process::id());
    let mut paths: Vec<_> = fs::read_dir(mpdfu_runtime::config::temp_dir())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix) || name.starts_with(&helper_prefix))
        })
        .collect();
    paths.sort();
    Ok(paths)
}

#[test]
fn cancelling_a_live_scan_helper_kills_it_and_writes_nothing() -> TestResult {
    if std::env::var_os("MPDFU_SCAN_CANCEL_CHILD").is_some() {
        return run_live_cancel_probe();
    }

    let dir = tempfile::tempdir()?;
    let script = dir.path().join("fake_scanimage.py");
    fs::write(&script, FAKE)?;
    let marker = dir.path().join("started.marker");
    let out = dir.path().join("out");
    fs::create_dir_all(&out)?;
    let python = if cfg!(windows) { "python" } else { "python3" };
    let helper_spec = format!("{python}|{}|{}", script.display(), marker.display());
    let child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "cancelling_a_live_scan_helper_kills_it_and_writes_nothing",
            "--nocapture",
        ])
        .env("MPDFU_SCAN_CANCEL_CHILD", "1")
        .env("MPDFU_SCANIMAGE", helper_spec)
        .env("MPDFU_SCAN_MARKER", &marker)
        .env("MPDFU_SCAN_OUT", &out)
        .output()?;
    assert!(
        child.status.success(),
        "active cancellation subprocess failed:\n{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    eprintln!("{}", String::from_utf8_lossy(&child.stdout));
    eprintln!("{}", String::from_utf8_lossy(&child.stderr));
    assert!(marker.is_file(), "the fake helper never started");
    assert!(
        !marker.with_file_name("started.marker.finished").exists(),
        "the child must be killed rather than run to completion"
    );
    assert_eq!(fs::read_dir(&out)?.count(), 0, "no output or page files");
    Ok(())
}

fn run_live_cancel_probe() -> TestResult {
    let marker = std::env::var_os("MPDFU_SCAN_MARKER")
        .map(PathBuf::from)
        .ok_or("cancel probe marker is missing")?;
    let out = std::env::var_os("MPDFU_SCAN_OUT")
        .map(PathBuf::from)
        .ok_or("cancel probe output path is missing")?;
    let backend = SaneBackend::default();
    let settings = CaptureSettings {
        backend: "sane".to_owned(),
        device: Some("fake-scanner".to_owned()),
        timeout_secs: 30,
        max_pages: 2,
        ..CaptureSettings::default()
    };
    let task = ScanTask::new(settings);
    let started = Instant::now();
    let mut observer = CancellingObserver {
        marker: marker.clone(),
        events: AtomicU32::new(0),
        started_at: started,
        cancel_observed_nanos: AtomicU64::new(0),
    };

    let before_temps = scan_temp_paths()?;
    let err = match run_scan(
        &task,
        &OperationContext::new(),
        &backend,
        &mut observer,
        None,
    ) {
        Ok(_) => return Err("cancelled scan unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 8, "error: {err}");
    let cancel_observed_nanos = observer.cancel_observed_nanos.load(Ordering::Relaxed);
    assert!(
        cancel_observed_nanos > 0,
        "observer did not see live cancellation"
    );
    let cancel_latency = started
        .elapsed()
        .saturating_sub(Duration::from_nanos(cancel_observed_nanos));
    eprintln!(
        "live scan child cancellation acknowledged in {} ms",
        cancel_latency.as_millis()
    );
    assert!(
        cancel_latency < Duration::from_secs(1),
        "the live helper must acknowledge cancellation within one second"
    );
    assert!(marker.is_file(), "the helper never started");
    assert!(
        !marker.with_file_name("started.marker.finished").exists(),
        "the child must be killed rather than run to completion"
    );
    assert!(
        !out.join("scan-scan.pdf").exists(),
        "no output may be written"
    );
    assert!(
        observer.events.load(Ordering::Relaxed) > 0,
        "progress must be visible"
    );
    assert_eq!(fs::read_dir(&out)?.count(), 0, "capture workspace is empty");
    assert_eq!(
        scan_temp_paths()?,
        before_temps,
        "all scan temp work is removed"
    );
    Ok(())
}
