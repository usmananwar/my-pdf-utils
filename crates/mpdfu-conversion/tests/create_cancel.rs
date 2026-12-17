//! Regression tests for Create cancellation and early bound enforcement.

mod support;

use std::cell::Cell;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mpdfu_conversion::image2pdf::{
    ConversionObserver, Image2PdfTask, Limits, build_document_with_limits,
};
use mpdfu_runtime::OperationContext;
use support::{multipage_tiff_bytes, png_bytes, rgb_image};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Default)]
struct TestObserver {
    cancelled: Cell<bool>,
    events: Cell<u32>,
    stages: Vec<String>,
}

impl ConversionObserver for TestObserver {
    fn progress(&mut self, _done: u32, _total: u32, stage: &str) {
        self.events.set(self.events.get() + 1);
        self.stages.push(stage.to_owned());
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }
}

#[test]
fn cancellation_stops_before_work_with_no_output_or_input_change() -> TestResult {
    let temp = tempfile::tempdir()?;
    let mut inputs = Vec::new();
    for index in 0..12 {
        let path = temp.path().join(format!("img-{index:02}.png"));
        fs::write(
            &path,
            png_bytes(&rgb_image(20, 12, u8::try_from(index).unwrap_or(0))),
        )?;
        inputs.push(path);
    }
    let originals: Vec<Vec<u8>> = inputs.iter().map(fs::read).collect::<Result<_, _>>()?;
    let mut observer = TestObserver::default();
    observer.cancelled.set(true);
    let task = Image2PdfTask::new(inputs.clone());
    let started = Instant::now();
    let err = match build_document_with_limits(
        &task,
        &OperationContext::new(),
        None,
        &mut observer,
        &Limits::default(),
    ) {
        Ok(_) => return Err("cancelled job unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 8);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "cancel must be acknowledged within one second"
    );
    let after: Vec<Vec<u8>> = inputs.iter().map(fs::read).collect::<Result<_, _>>()?;
    assert_eq!(originals, after, "inputs must not be modified on cancel");
    assert_eq!(
        fs::read_dir(temp.path())?.count(),
        inputs.len(),
        "no temp files"
    );
    Ok(())
}

struct CancelOnFirst {
    inner: TestObserver,
}

impl ConversionObserver for CancelOnFirst {
    fn progress(&mut self, done: u32, total: u32, stage: &str) {
        self.inner.progress(done, total, stage);
        if done == 0 {
            self.inner.cancelled.set(true);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

#[test]
fn progress_is_visible_before_cancellation() -> TestResult {
    let temp = tempfile::tempdir()?;
    let mut inputs = Vec::new();
    for index in 0..4 {
        let path = temp.path().join(format!("p-{index}.png"));
        fs::write(&path, png_bytes(&rgb_image(16, 16, 7)))?;
        inputs.push(path);
    }
    let task = Image2PdfTask::new(inputs);
    // Cancel from inside the first progress callback: proves progress is
    // emitted before the job blocks on later work.
    let mut observer = CancelOnFirst {
        inner: TestObserver::default(),
    };
    let err = match build_document_with_limits(
        &task,
        &OperationContext::new(),
        None,
        &mut observer,
        &Limits::default(),
    ) {
        Ok(_) => return Err("cancelled job unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 8);
    assert!(
        observer.inner.events.get() >= 1,
        "at least one progress event must be visible"
    );
    assert!(!observer.inner.stages.is_empty());
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn huge_declared_dimensions_are_rejected_before_decode() -> TestResult {
    let temp = tempfile::tempdir()?;
    // Start from a valid tiny PNG, then declare huge dimensions and fix the
    // IHDR CRC. The original IDAT remains valid so decoder creation succeeds;
    // only the header bound should reject it.
    let mut bytes = png_bytes(&rgb_image(2, 2, 3));
    let width = 100_000_u32.to_be_bytes();
    let height = 100_000_u32.to_be_bytes();
    if bytes.len() >= 29 {
        bytes[16..20].copy_from_slice(&width);
        bytes[20..24].copy_from_slice(&height);
        let mut crc_input = Vec::from(b"IHDR");
        crc_input.extend_from_slice(&bytes[16..29]);
        bytes[29..33].copy_from_slice(&crc32(&crc_input).to_be_bytes());
    }
    let path = temp.path().join("huge.png");
    fs::write(&path, &bytes)?;
    let task = Image2PdfTask::new(vec![path]);
    let limits = Limits {
        max_image_pixels: 1_000_000,
        ..Limits::default()
    };
    let started = Instant::now();
    let err = match build_document_with_limits(
        &task,
        &OperationContext::new(),
        None,
        &mut TestObserver::default(),
        &limits,
    ) {
        Ok(_) => return Err("oversized image unexpectedly built".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);
    assert!(err.to_string().to_ascii_lowercase().contains("pixel limit"));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the bound must be checked before decoding"
    );
    Ok(())
}

#[test]
fn multipage_page_budget_is_checked_before_frame_decode() -> TestResult {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("two.tiff");
    fs::write(
        &path,
        multipage_tiff_bytes(&rgb_image(8, 8, 1), &rgb_image(8, 8, 2)),
    )?;
    let task = Image2PdfTask::new(vec![path]);
    let limits = Limits {
        max_pages: 1,
        ..Limits::default()
    };
    let err = match build_document_with_limits(
        &task,
        &OperationContext::new(),
        None,
        &mut TestObserver::default(),
        &limits,
    ) {
        Ok(_) => return Err("over-budget TIFF unexpectedly built".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);
    assert!(err.to_string().to_ascii_lowercase().contains("page limit"));
    let _paths: Vec<PathBuf> = Vec::new();
    Ok(())
}
