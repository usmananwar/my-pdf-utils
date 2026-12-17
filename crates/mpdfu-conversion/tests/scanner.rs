//! Scanner adapter contract tests using deterministic mocks on every platform.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mpdfu_conversion::image2pdf::OcrRequest;
use mpdfu_conversion::scan::{ScanTask, run_scan};
use mpdfu_conversion::scanner::{
    CaptureObserver, CapturePreferences, CaptureSettings, DuplexMode, MockBackend,
    NoopCaptureObserver, ScanColorMode, ScannerBackend, ScannerCapabilities, ScannerDevice,
    absent_backend_message, backend_by_id, default_backend_id, load_preferences, save_preferences,
};
use mpdfu_engine::Document;
use mpdfu_runtime::OperationContext;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[test]
fn mock_backend_reports_devices_and_capabilities() -> TestResult {
    let backend = MockBackend::default();
    backend.availability()?;
    let devices = backend.list_devices()?;
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, "mock-1");
    let caps = backend.capabilities("mock-1")?;
    assert!(caps.duplex);
    assert!(caps.max_pages >= 2);
    let err = match backend.capabilities("unknown") {
        Ok(_) => return Err("unknown device unexpectedly resolved".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);
    Ok(())
}

#[test]
fn capture_settings_defaults_and_validation_are_stable() -> TestResult {
    let settings = CaptureSettings::default();
    assert_eq!(settings.dpi, 300);
    assert_eq!(settings.color, ScanColorMode::Color);
    assert_eq!(settings.duplex, DuplexMode::Single);
    assert!(settings.multi_page);
    assert_eq!(settings.backend, default_backend_id());
    settings.validate()?;
    let mut invalid = settings.clone();
    invalid.dpi = 10;
    let Err(err) = invalid.validate() else {
        return Err("invalid settings unexpectedly accepted".into());
    };
    assert_eq!(err.exit_code(), 2);
    Ok(())
}

#[test]
fn mock_acquisition_produces_a_verifiable_multipage_pdf() -> TestResult {
    let temp = tempfile::tempdir()?;
    let backend = MockBackend {
        pages: 3,
        ..MockBackend::default()
    };
    let mut task = ScanTask::new(CaptureSettings {
        device: Some("mock-1".to_owned()),
        multi_page: true,
        max_pages: 5,
        ..CaptureSettings::default()
    });
    task.base_stem = Some("scan-test".to_owned());
    let built = run_scan(
        &task,
        &OperationContext::new(),
        &backend,
        &mut NoopCaptureObserver,
        None,
    )?;
    assert_eq!(built.outcome.pages, 3);
    assert_eq!(built.outcome.captured_pages.len(), 3);
    assert_eq!(built.outcome.placements.len(), 3);
    let preview = built
        .outcome
        .preview_png
        .as_deref()
        .ok_or("scan result did not retain a thumbnail")?;
    let preview_image = image::load_from_memory(preview)?;
    assert!(preview_image.width() <= 160);
    assert!(preview_image.height() <= 120);
    let document = Document::open_from_bytes(&built.bytes, None)?;
    assert_eq!(document.page_count(), 3);
    assert_eq!(built.outcome.backend, "mock");
    assert!(
        built
            .outcome
            .warnings
            .iter()
            .any(|w| w.contains("60 dpi") || w.contains("dpi"))
    );
    let _ = temp;
    Ok(())
}

#[test]
fn duplex_and_single_page_controls_are_honoured() -> TestResult {
    let backend = MockBackend {
        pages: 4,
        ..MockBackend::default()
    };
    let mut settings = CaptureSettings {
        device: Some("mock-1".to_owned()),
        duplex: DuplexMode::LongEdge,
        multi_page: true,
        max_pages: 10,
        ..CaptureSettings::default()
    };
    settings.validate()?;
    let mut task = ScanTask::new(settings.clone());
    task.base_stem = Some("duplex".to_owned());
    let both = run_scan(
        &task,
        &OperationContext::new(),
        &backend,
        &mut NoopCaptureObserver,
        None,
    )?;
    assert_eq!(both.outcome.pages, 4);

    settings.multi_page = false;
    let mut task = ScanTask::new(settings);
    task.base_stem = Some("single".to_owned());
    let one = run_scan(
        &task,
        &OperationContext::new(),
        &backend,
        &mut NoopCaptureObserver,
        None,
    )?;
    assert_eq!(one.outcome.pages, 1);
    Ok(())
}

#[test]
fn timeout_and_fault_are_bounded_and_clear() -> TestResult {
    let timeout_backend = MockBackend {
        timeout: Some(1),
        ..MockBackend::default()
    };
    let task = ScanTask::new(CaptureSettings {
        device: Some("mock-1".to_owned()),
        timeout_secs: 1,
        max_pages: 5,
        ..CaptureSettings::default()
    });
    let err = match run_scan(
        &task,
        &OperationContext::new(),
        &timeout_backend,
        &mut NoopCaptureObserver,
        None,
    ) {
        Ok(_) => return Err("simulated timeout unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 8);
    assert!(err.to_string().to_ascii_lowercase().contains("timed out"));

    let failed = MockBackend {
        failure: Some("paper jam".to_owned()),
        ..MockBackend::default()
    };
    let err = match run_scan(
        &task,
        &OperationContext::new(),
        &failed,
        &mut NoopCaptureObserver,
        None,
    ) {
        Ok(_) => return Err("simulated fault unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);
    assert!(err.to_string().contains("paper jam"));
    Ok(())
}

struct CancellingObserver(Arc<AtomicBool>);

impl CaptureObserver for CancellingObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[test]
fn cancellation_is_acknowledged_promptly() -> TestResult {
    let flag = Arc::new(AtomicBool::new(true));
    let mut observer = CancellingObserver(Arc::clone(&flag));
    let backend = MockBackend::default();
    let task = ScanTask::new(CaptureSettings {
        device: Some("mock-1".to_owned()),
        max_pages: 5,
        ..CaptureSettings::default()
    });
    let started = std::time::Instant::now();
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
    assert_eq!(err.exit_code(), 8);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "cancellation must be acknowledged quickly"
    );
    Ok(())
}

#[test]
fn absent_platform_helper_reports_actionable_message() -> TestResult {
    let message = absent_backend_message();
    assert!(message.contains("SANE"));
    assert!(message.contains("Windows"));
    assert!(message.contains("macOS"));
    assert!(message.contains("no local scanner backend"));
    for id in ["sane", "wia", "imagecapture"] {
        assert!(backend_by_id(id).is_ok(), "backend {id} should resolve");
    }
    for id in ["bogus", "mock"] {
        let err = match backend_by_id(id) {
            Ok(_) => return Err(format!("backend {id} should not resolve").into()),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 2);
    }
    Ok(())
}

#[test]
fn preferences_persist_across_restarts() -> TestResult {
    let temp = tempfile::tempdir()?;
    let saved = CapturePreferences {
        settings: CaptureSettings {
            backend: "sane".to_owned(),
            device: Some("scanner-2".to_owned()),
            dpi: 600,
            color: ScanColorMode::Grayscale,
            duplex: DuplexMode::ShortEdge,
            page_size: "letter".to_owned(),
            multi_page: false,
            timeout_secs: 45,
            max_pages: 7,
        },
        backend: "sane".to_owned(),
    };
    save_preferences(temp.path(), &saved)?;
    let loaded = load_preferences(temp.path())?;
    assert_eq!(loaded, saved);
    Ok(())
}

#[test]
fn unknown_device_and_unsupported_dpi_are_rejected() -> TestResult {
    let backend = MockBackend::default();
    let task = ScanTask::new(CaptureSettings {
        device: Some("missing".to_owned()),
        ..CaptureSettings::default()
    });
    let err = match run_scan(
        &task,
        &OperationContext::new(),
        &backend,
        &mut NoopCaptureObserver,
        None,
    ) {
        Ok(_) => return Err("unknown device unexpectedly accepted".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);

    let weak = MockBackend {
        capabilities: ScannerCapabilities {
            min_dpi: 300,
            max_dpi: 300,
            ..ScannerCapabilities::default()
        },
        ..MockBackend::default()
    };
    let task = ScanTask::new(CaptureSettings {
        device: Some("mock-1".to_owned()),
        dpi: 600,
        ..CaptureSettings::default()
    });
    let err = match run_scan(
        &task,
        &OperationContext::new(),
        &weak,
        &mut NoopCaptureObserver,
        None,
    ) {
        Ok(_) => return Err("out-of-range DPI unexpectedly accepted".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 2);
    Ok(())
}

#[test]
fn ocr_request_is_forwarded_to_the_layout_builder() -> TestResult {
    let backend = MockBackend::default();
    let mut task = ScanTask::new(CaptureSettings {
        device: Some("mock-1".to_owned()),
        multi_page: false,
        ..CaptureSettings::default()
    });
    task.ocr = Some(OcrRequest::default());
    // No OCR assistant is injected, so the request is rejected before any
    // helper starts: proves the flag is carried through the controller.
    let err = match run_scan(
        &task,
        &OperationContext::new(),
        &backend,
        &mut NoopCaptureObserver,
        None,
    ) {
        Ok(_) => return Err("OCR request without assistant unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 9);
    Ok(())
}

#[test]
fn device_model_is_plain_data() -> TestResult {
    let device = ScannerDevice {
        id: "d1".to_owned(),
        name: "Device One".to_owned(),
        backend: "mock".to_owned(),
    };
    let json = serde_json::to_string(&device)?;
    let back: ScannerDevice = serde_json::from_str(&json)?;
    assert_eq!(back, device);
    Ok(())
}
