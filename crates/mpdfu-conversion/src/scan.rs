//! Scanner capture controller shared by the CLI and GUI.
//!
//! A backend captures page images into a private temporary directory, then
//! the same image-to-PDF builder used by the `image2pdf` verb turns them into
//! one verified PDF. This guarantees that scan and image runs share layout,
//! naming, OCR integration and output verification.

use std::path::PathBuf;

use image::ImageEncoder as _;
use mpdfu_runtime::{MpdfuError, OperationContext, Result};
use serde::{Deserialize, Serialize};

use crate::image2pdf::{
    BuiltImagePdf, ConversionObserver, FitMode, Image2PdfTask, ImageLayout, OcrAssistant,
    OcrRequest, OrderMode, PageOrientation, PagePlacement, PageSizeOption, build_document_with,
    secret_from_text,
};
use crate::ocr_hook::CliOcrAssistant;
use crate::scanner::{
    CaptureObserver, CaptureSettings, NoopCaptureObserver, ScannerBackend, backend_by_id,
};

/// One scanner job.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanTask {
    /// Capture settings.
    pub settings: CaptureSettings,
    /// Base stem for deterministic output naming.
    pub base_stem: Option<String>,
    /// Optional OCR settings.
    pub ocr: Option<OcrRequest>,
}

impl ScanTask {
    /// Build a task from settings.
    #[must_use]
    pub fn new(settings: CaptureSettings) -> Self {
        Self {
            settings,
            base_stem: None,
            ocr: None,
        }
    }

    /// Validate the task before contacting a backend.
    ///
    /// # Errors
    /// Usage error for invalid settings.
    pub fn validate(&self) -> Result<()> {
        self.settings.validate()?;
        if let Some(ocr) = &self.ocr {
            ocr.validate()?;
        }
        Ok(())
    }
}

/// Result of a completed scan run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanOutcome {
    /// Devices discovered before capture.
    pub devices: Vec<crate::scanner::ScannerDevice>,
    /// Backend identifier used.
    pub backend: String,
    /// Device identifier used.
    pub device: String,
    /// Captured page image paths (in document order).
    pub captured_pages: Vec<String>,
    /// Page geometry in the built PDF.
    pub placements: Vec<PagePlacement>,
    /// Page count.
    pub pages: u32,
    /// Whether OCR was enabled.
    pub ocr: bool,
    /// Non-fatal warnings.
    pub warnings: Vec<String>,
    /// Small PNG thumbnail of the first captured page, kept for GUI preview.
    #[serde(skip)]
    pub preview_png: Option<Vec<u8>>,
}

/// In-memory scan result ready for atomic output writing.
#[derive(Debug, Clone)]
pub struct BuiltScan {
    /// Verified PDF bytes.
    pub bytes: Vec<u8>,
    /// Structured outcome data.
    pub outcome: ScanOutcome,
}

fn first_page_thumbnail(pages: &[PathBuf]) -> Option<Vec<u8>> {
    let image = image::open(pages.first()?).ok()?;
    let thumb = image.thumbnail(160, 120).to_rgb8();
    let mut bytes = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut bytes);
    encoder
        .write_image(
            thumb.as_raw(),
            thumb.width(),
            thumb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(bytes)
}

struct PdfObserver<'a> {
    inner: &'a mut dyn CaptureObserver,
}

impl ConversionObserver for PdfObserver<'_> {
    fn progress(&mut self, done: u32, total: u32, stage: &str) {
        self.inner.progress(done, total, stage);
    }

    fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

/// Run one scan job against `backend`.
///
/// # Errors
/// Typed runtime errors for an unavailable helper, missing device, timeout,
/// cancellation, capture failure, invalid output, or OCR failure.
#[allow(
    clippy::too_many_lines,
    clippy::assigning_clones,
    reason = "discovery, capture, layout and OCR form one pipeline"
)]
pub fn run_scan(
    task: &ScanTask,
    context: &OperationContext,
    backend: &dyn ScannerBackend,
    observer: &mut dyn CaptureObserver,
    ocr: Option<&dyn OcrAssistant>,
) -> Result<BuiltScan> {
    task.validate()?;
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("scan"));
    }
    observer.progress(0, 4, "checking scanner helper");
    backend.availability()?;
    observer.progress(1, 4, "listing devices");
    let devices = backend.list_devices()?;
    if devices.is_empty() {
        return Err(MpdfuError::unsupported(format!(
            "no scanner device was found by the {} backend; connect a device or choose another backend",
            backend.label()
        )));
    }
    let device = match &task.settings.device {
        Some(id) => devices
            .iter()
            .find(|device| &device.id == id)
            .ok_or_else(|| MpdfuError::unsupported(format!("unknown scanner device '{id}'")))?
            .clone(),
        None => devices[0].clone(),
    };
    observer.progress(2, 4, "checking capabilities");
    let capabilities = backend.capabilities(&device.id)?;
    if task.settings.dpi < capabilities.min_dpi || task.settings.dpi > capabilities.max_dpi {
        return Err(MpdfuError::usage(format!(
            "requested DPI {} is outside the device range {}..{}",
            task.settings.dpi, capabilities.min_dpi, capabilities.max_dpi
        )));
    }
    if task.settings.duplex.is_duplex() && !capabilities.duplex {
        return Err(MpdfuError::usage(
            "this device does not report duplex support; use --duplex single",
        ));
    }
    if task.settings.multi_page && task.settings.max_pages > capabilities.max_pages {
        return Err(MpdfuError::usage(format!(
            "requested page limit {} exceeds the device limit {}",
            task.settings.max_pages, capabilities.max_pages
        )));
    }

    let work = crate::scanner::unique_dir("scan-pages")?;
    let mut warnings = Vec::new();
    let pages = backend.acquire(
        &device.id,
        &task.settings,
        work.path(),
        observer,
        &mut warnings,
    )?;
    let preview_png = first_page_thumbnail(&pages);
    if pages.is_empty() {
        return Err(MpdfuError::unsupported(
            "the scanner produced no page images",
        ));
    }
    observer.progress(3, 4, "building PDF");

    let page_size = PageSizeOption::parse(&task.settings.page_size)?;
    let layout = ImageLayout {
        page: page_size,
        orientation: PageOrientation::Portrait,
        margin_points: 36.0,
        fit: FitMode::FitToPage,
        actual_dpi: 300.0,
        order: OrderMode::InputOrder,
    };
    let mut image_task = Image2PdfTask::new(pages.clone());
    image_task.base_stem = task.base_stem.clone();
    image_task.layout = layout;
    image_task.ocr = task.ocr.clone();

    let built: BuiltImagePdf = build_document_with(
        &image_task,
        context,
        ocr,
        &mut PdfObserver { inner: observer },
    )?;
    observer.progress(4, 4, "done");

    let mut final_warnings = built.warnings;
    final_warnings.extend(warnings);
    final_warnings.push(format!(
        "scanned with {} on '{}' at {} dpi",
        backend.label(),
        device.name,
        task.settings.dpi
    ));
    Ok(BuiltScan {
        bytes: built.bytes,
        outcome: ScanOutcome {
            devices,
            backend: backend.id().to_owned(),
            device: device.id,
            captured_pages: pages
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            placements: built.placements,
            pages: u32::try_from(pages.len()).unwrap_or(u32::MAX),
            ocr: task.ocr.is_some(),
            warnings: final_warnings,
            preview_png,
        },
    })
}

/// Run a scan with the default CLI OCR assistant when OCR is requested.
///
/// # Errors
/// Propagates typed errors from [`run_scan`].
pub fn run_scan_with_default_ocr(
    task: &ScanTask,
    context: &OperationContext,
    backend: &dyn ScannerBackend,
    observer: &mut dyn CaptureObserver,
) -> Result<BuiltScan> {
    let default_ocr = CliOcrAssistant;
    let ocr: Option<&dyn OcrAssistant> =
        task.ocr.as_ref().map(|_| &default_ocr as &dyn OcrAssistant);
    run_scan(task, context, backend, observer, ocr)
}

/// Editable scanner settings shared by the CLI flags and GUI form.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is an independent flag mirrored from the CLI/GUI"
)]
#[derive(Debug, Clone, PartialEq)]
pub struct ScanForm {
    /// Backend text.
    pub backend: String,
    /// Device identifier text (empty selects the first device).
    pub device: String,
    /// Resolution text.
    pub dpi: String,
    /// Colour mode text.
    pub color: String,
    /// Duplex text.
    pub duplex: String,
    /// Page-size text.
    pub page_size: String,
    /// Collect multiple pages.
    pub multi_page: bool,
    /// Timeout text in seconds.
    pub timeout_secs: String,
    /// Maximum pages text.
    pub max_pages: String,
    /// Enable OCR.
    pub ocr: bool,
    /// OCR language codes.
    pub ocr_lang: String,
    /// Explicit OCR helper path.
    pub ocr_helper: String,
    /// Explicit OCR tessdata directory.
    pub ocr_tessdata: String,
    /// OCR DPI.
    pub ocr_dpi: u32,
    /// Base name for output.
    pub base_stem: String,
    /// Output directory override.
    pub out_dir: String,
    /// Allow overwrite.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
    /// Password text (stored in the context as a secret).
    pub password: String,
}

impl Default for ScanForm {
    fn default() -> Self {
        let settings = CaptureSettings::default();
        Self {
            backend: settings.backend,
            device: String::new(),
            dpi: settings.dpi.to_string(),
            color: settings.color.as_str().to_owned(),
            duplex: settings.duplex.as_str().to_owned(),
            page_size: settings.page_size.clone(),
            multi_page: settings.multi_page,
            timeout_secs: settings.timeout_secs.to_string(),
            max_pages: settings.max_pages.to_string(),
            ocr: false,
            ocr_lang: "eng".to_owned(),
            ocr_helper: String::new(),
            ocr_tessdata: String::new(),
            ocr_dpi: 300,
            base_stem: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
            password: String::new(),
        }
    }
}

impl ScanForm {
    /// Build a form from persisted capture preferences.
    #[must_use]
    pub fn from_preferences(prefs: &crate::scanner::CapturePreferences) -> Self {
        let settings = &prefs.settings;
        Self {
            backend: settings.backend.clone(),
            device: settings.device.clone().unwrap_or_default(),
            dpi: settings.dpi.to_string(),
            color: settings.color.as_str().to_owned(),
            duplex: settings.duplex.as_str().to_owned(),
            page_size: settings.page_size.clone(),
            multi_page: settings.multi_page,
            timeout_secs: settings.timeout_secs.to_string(),
            max_pages: settings.max_pages.to_string(),
            ..Self::default()
        }
    }

    /// Convert the current form values into persistable preferences.
    ///
    /// # Errors
    /// Usage error for malformed numeric or enum fields.
    pub fn to_preferences(&self) -> Result<crate::scanner::CapturePreferences> {
        let task = self.build_task()?;
        Ok(crate::scanner::CapturePreferences {
            settings: task.settings,
            backend: self.backend.clone(),
        })
    }

    /// Build the shared task from the form values.
    ///
    /// # Errors
    /// Usage error for malformed numeric controls or an unknown backend.
    pub fn build_task(&self) -> Result<ScanTask> {
        let number = |text: &str, label: &str| -> Result<u32> {
            text.trim()
                .parse::<u32>()
                .map_err(|_| MpdfuError::usage(format!("{label} must be a whole number")))
        };
        let settings = CaptureSettings {
            backend: self.backend.trim().to_owned(),
            device: if self.device.trim().is_empty() {
                None
            } else {
                Some(self.device.trim().to_owned())
            },
            dpi: number(&self.dpi, "scan DPI")?,
            color: crate::scanner::ScanColorMode::parse(&self.color)?,
            duplex: crate::scanner::DuplexMode::parse(&self.duplex)?,
            page_size: self.page_size.trim().to_owned(),
            multi_page: self.multi_page,
            timeout_secs: u64::from(number(&self.timeout_secs, "scan timeout")?),
            max_pages: number(&self.max_pages, "scan page limit")?,
        };
        let ocr = self.ocr.then(|| OcrRequest {
            languages: self.ocr_lang.clone(),
            helper: optional_path(&self.ocr_helper),
            tessdata: optional_path(&self.ocr_tessdata),
            dpi: self.ocr_dpi,
        });
        let mut task = ScanTask::new(settings);
        if !self.base_stem.trim().is_empty() {
            task.base_stem = Some(self.base_stem.trim().to_owned());
        }
        task.ocr = ocr;
        Ok(task)
    }

    /// Global operation context mirroring the form's checkboxes.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: optional_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            password: secret_from_text(&self.password),
            ..OperationContext::new()
        }
    }

    /// Equivalent CLI argv tokens for this form (used by equivalence tests).
    #[must_use]
    pub fn cli_args(&self) -> Vec<String> {
        let mut args = vec![
            "--backend".to_owned(),
            self.backend.clone(),
            "--dpi".to_owned(),
            self.dpi.clone(),
            "--color".to_owned(),
            self.color.clone(),
            "--duplex".to_owned(),
            self.duplex.clone(),
            "--page-size".to_owned(),
            self.page_size.clone(),
            "--timeout".to_owned(),
            self.timeout_secs.clone(),
            "--max-pages".to_owned(),
            self.max_pages.clone(),
            "--base-stem".to_owned(),
            self.base_stem.clone(),
        ];
        if !self.device.trim().is_empty() {
            args.extend(["--device".to_owned(), self.device.clone()]);
        }
        if self.multi_page {
            args.push("--multi-page".to_owned());
        }
        if self.ocr {
            args.push("--ocr".to_owned());
            args.extend(["--ocr-lang".to_owned(), self.ocr_lang.clone()]);
            args.extend(["--ocr-dpi".to_owned(), self.ocr_dpi.to_string()]);
            if !self.ocr_helper.trim().is_empty() {
                args.extend(["--ocr-helper".to_owned(), self.ocr_helper.clone()]);
            }
            if !self.ocr_tessdata.trim().is_empty() {
                args.extend(["--ocr-tessdata".to_owned(), self.ocr_tessdata.clone()]);
            }
        }
        args
    }

    /// Resolve the backend described by this form.
    ///
    /// # Errors
    /// Usage error for an unknown backend id.
    pub fn backend(&self) -> Result<Box<dyn ScannerBackend>> {
        backend_by_id(&self.backend)
    }
}

/// Observer that does nothing; convenient for synchronous tests.
#[must_use]
pub fn noop_observer() -> NoopCaptureObserver {
    NoopCaptureObserver
}

fn optional_path(text: &str) -> Option<PathBuf> {
    if text.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(text.trim()))
    }
}

/// Re-export the shared mock backend for backend injection in tests.
pub use crate::scanner::MockBackend;
