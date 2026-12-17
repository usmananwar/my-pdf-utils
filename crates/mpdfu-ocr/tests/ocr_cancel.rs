//! Active-job cancellation for the OCR helper process.
//!
//! A locally compiled fake helper answers `--version`, writes a marker and
//! sleeps during recognition. The observer cancels as soon as the marker
//! appears; the child must be killed, no output written, and no temp left.

use image::ImageEncoder as _;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mpdfu_ocr::{OcrOptions, OcrTask, OrientationMode, PageSelection, execute_task};
use mpdfu_runtime::OperationContext;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const FAKE_HELPER: &str = r#"
use std::env;
use std::fs;
use std::thread;
use std::time::Duration;
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--version") {
        println!("tesseract 5.4.0");
        return;
    }
    let marker = env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.join("started.marker")));
    if let Some(path) = &marker { let _ = fs::write(path, "started"); }
    thread::sleep(Duration::from_secs(20));
    if let Some(path) = &marker { let _ = fs::write(path.with_extension("marker.finished"), "finished"); }
}
"#;

struct CancelOnMarker {
    marker: PathBuf,
    started_at: Instant,
    cancel_observed_nanos: AtomicU64,
}

impl mpdfu_ocr::ProgressObserver for CancelOnMarker {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}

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

fn tiny_pdf(path: &Path) -> TestResult {
    let mut document = mpdfu_engine::PdfEngine::new().image_to_document(path, 300.0)?;
    fs::write(path.with_extension("pdf"), document.to_bytes()?)?;
    Ok(())
}

fn ocr_temp_paths() -> TestResult<Vec<PathBuf>> {
    let prefix = format!("mpdfu-ocr-{}-", std::process::id());
    let mut paths: Vec<_> = fs::read_dir(mpdfu_runtime::config::temp_dir())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    paths.sort();
    Ok(paths)
}

#[test]
fn cancelling_a_live_ocr_helper_kills_it_and_writes_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source_rs = dir.path().join("fake_tesseract.rs");
    let helper = if cfg!(windows) {
        dir.path().join("fake_tesseract.exe")
    } else {
        dir.path().join("fake_tesseract")
    };
    fs::write(&source_rs, FAKE_HELPER)?;
    let compiled = Command::new("rustc")
        .args(["-O", "--edition=2021"])
        .arg(&source_rs)
        .arg("-o")
        .arg(&helper)
        .status()?;
    if !compiled.success() {
        return Err("could not compile the fake OCR helper".into());
    }

    let tessdata = dir.path().join("tessdata");
    fs::create_dir_all(&tessdata)?;
    let mut eng = vec![0x18_u8, 0, 0, 0];
    eng.extend(vec![0_u8; 1024]);
    fs::write(tessdata.join("eng.traineddata"), eng)?;

    let image_path = dir.path().join("input.png");
    let mut png = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png);
    encoder.write_image(&[255_u8; 16], 2, 2, image::ExtendedColorType::Rgba8)?;
    fs::write(&image_path, &png)?;
    let pdf = image_path.with_extension("pdf");
    tiny_pdf(&image_path)?;

    let marker = dir.path().join("started.marker");
    let output = dir.path().join("out.pdf");

    let options = OcrOptions {
        pages: PageSelection::all(),
        languages: vec!["eng".to_owned()],
        dpi: 300,
        orientation: OrientationMode::Off,
        helper: Some(helper),
        helper_sha256: None,
        tessdata: Some(tessdata),
        config_dir: Some(dir.path().join("config")),
        out: Some(output.clone()),
    };
    let task = OcrTask::new(&pdf, options);
    let started = Instant::now();
    let mut observer = CancelOnMarker {
        marker: marker.clone(),
        started_at: started,
        cancel_observed_nanos: AtomicU64::new(0),
    };
    let before_temps = ocr_temp_paths()?;
    let err = match execute_task(&task, &OperationContext::new(), &mut observer) {
        Ok(_) => return Err("cancelled OCR unexpectedly succeeded".into()),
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
        "live OCR child cancellation acknowledged in {} ms",
        cancel_latency.as_millis()
    );
    assert!(
        cancel_latency < Duration::from_secs(1),
        "the live helper must acknowledge cancellation within one second"
    );
    assert!(marker.is_file(), "the fake helper never started");
    assert!(
        !marker.with_file_name("started.marker.finished").exists(),
        "the child must be killed rather than run to completion"
    );
    assert!(!output.exists(), "cancelled OCR must not write output");
    assert_eq!(ocr_temp_paths()?, before_temps, "OCR temp work is removed");
    Ok(())
}
