//! Conversion-domain screen: the Create and Convert workspaces.
//!
//! Three panels share one job bridge: image-to-PDF (ordering, layout,
//! optional local OCR), scanner capture (backend, device, settings and
//! multi-page collection), and PDF-to-format conversion (Office, HTML, RTF,
//! TXT, images and PDF/A). All use the shared domain controllers with a
//! job-aware observer so progress and cancellation stay responsive.
//! OCR-assisted work calls the OCR domain directly from this frontend — it
//! never starts the GUI executable as if it were the CLI. All visible strings
//! come from the English bundle through [`TextId`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_conversion::scan::{ScanForm, ScanTask};
use mpdfu_conversion::scanner::{
    CaptureObserver, ScannerBackend, ScannerDevice, backend_by_id, load_preferences_from_env,
    save_preferences_to_env,
};
use mpdfu_conversion::{
    ConversionObserver, ConvertFormat, ConvertOcrAssistant, ConvertOptions, ConvertTask,
    Image2PdfForm, Image2PdfTask, OcrAssistant, OcrRequest, OcrRun,
    PageSelection as ConvertPageSelection, PdfaProfile, build_document_with, cli,
    execute_convert_with_observer, plan_image_output, plan_scan_output, run_scan,
};
use mpdfu_ocr::{NoopObserver, OcrOptions, OcrTask, OrientationMode, PageSelection, execute_task};
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager, JobStatus};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

type SharedResult = Arc<Mutex<Option<Result<CommandOutcome>>>>;

#[derive(Clone)]
struct PreviewTexture(egui::TextureHandle);

impl std::fmt::Debug for PreviewTexture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PreviewTexture")
    }
}

/// Which conversion-domain panel is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CreateTab {
    /// Image-to-PDF panel.
    #[default]
    Image,
    /// Scanner panel.
    Scan,
    /// PDF-to-format Convert panel.
    Convert,
}

/// Register every screen the conversion domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_conversion::SCREENS {
        registry.register(*spec, |spec| Box::new(ConversionScreen::new(spec)));
    }
}

struct JobObserver {
    ctx: JobContext,
}

impl CaptureObserver for JobObserver {
    fn progress(&mut self, done: u32, total: u32, message: &str) {
        self.ctx.progress(done, total);
        if !message.is_empty() {
            self.ctx.message(message);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

/// GUI-side OCR step: calls the OCR domain directly, never `current_exe()`.
struct GuiOcrAssistant;

struct OcrBridge<'a> {
    inner: &'a mut dyn ConversionObserver,
}

impl mpdfu_ocr::ProgressObserver for OcrBridge<'_> {
    fn progress(&mut self, done: u32, total: u32, message: &str) {
        self.inner.progress(done, total, message);
    }

    fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

impl OcrAssistant for GuiOcrAssistant {
    fn add_searchable_layer_with_progress(
        &self,
        pdf_bytes: &[u8],
        request: &OcrRequest,
        deterministic: bool,
        observer: &mut dyn ConversionObserver,
    ) -> Result<OcrRun> {
        request.validate()?;
        let work = CreateTempDir::new("create-ocr")?;
        let source = work.path().join("image-only.pdf");
        let target = work.path().join("searchable.pdf");
        // i18n-exempt: internal diagnostic, not user-visible UI copy
        std::fs::write(&source, pdf_bytes).map_err(|err| {
            MpdfuError::internal(format!("cannot stage the temporary image PDF: {err}"))
        })?;
        let languages: Vec<String> = request
            .languages
            .split([',', '+'])
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .map(str::to_owned)
            .collect();
        let options = OcrOptions {
            pages: PageSelection::all(),
            languages,
            dpi: request.dpi,
            orientation: OrientationMode::Auto,
            helper: request.helper.clone(),
            helper_sha256: None,
            tessdata: request.tessdata.clone(),
            config_dir: None,
            out: Some(target.clone()),
        };
        let task = OcrTask::new(&source, options);
        let context = OperationContext {
            deterministic,
            ..OperationContext::new()
        };
        let mut bridge = OcrBridge { inner: observer };
        let outcome = execute_task(&task, &context, &mut bridge)?;
        if bridge.inner.is_cancelled() {
            return Err(MpdfuError::cancelled("image2pdf-ocr"));
        }
        // i18n-exempt: internal diagnostic, not user-visible UI copy
        let bytes = std::fs::read(&target).map_err(|err| {
            MpdfuError::internal(format!("the OCR step produced no searchable PDF: {err}"))
        })?;
        Ok(OcrRun {
            pdf_bytes: bytes,
            words: outcome
                .data
                .as_ref()
                .and_then(|value| value.get("words"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or(0),
            helper_version: String::new(),
        })
    }

    fn add_searchable_layer(
        &self,
        pdf_bytes: &[u8],
        request: &OcrRequest,
        deterministic: bool,
    ) -> Result<OcrRun> {
        request.validate()?;
        let work = CreateTempDir::new("create-ocr")?;
        let source = work.path().join("image-only.pdf");
        let target = work.path().join("searchable.pdf");
        // i18n-exempt: internal diagnostic, not user-visible UI copy
        std::fs::write(&source, pdf_bytes).map_err(|err| {
            MpdfuError::internal(format!("cannot stage the temporary image PDF: {err}"))
        })?;
        let languages: Vec<String> = request
            .languages
            .split([',', '+'])
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .map(str::to_owned)
            .collect();
        let options = OcrOptions {
            pages: PageSelection::all(),
            languages,
            dpi: request.dpi,
            orientation: OrientationMode::Auto,
            helper: request.helper.clone(),
            helper_sha256: None,
            tessdata: request.tessdata.clone(),
            config_dir: None,
            out: Some(target.clone()),
        };
        let task = OcrTask::new(&source, options);
        let context = OperationContext {
            deterministic,
            ..OperationContext::new()
        };
        let outcome = execute_task(&task, &context, &mut NoopObserver)?;
        // i18n-exempt: internal diagnostic, not user-visible UI copy
        let bytes = std::fs::read(&target).map_err(|err| {
            MpdfuError::internal(format!("the OCR step produced no searchable PDF: {err}"))
        })?;
        Ok(OcrRun {
            pdf_bytes: bytes,
            words: outcome
                .data
                .as_ref()
                .and_then(|value| value.get("words"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or(0),
            helper_version: String::new(),
        })
    }
}

/// Convert's OCR bridge: the same OCR-domain assistant Create uses, adapted
/// to the conversion crate's assistant trait. It never spawns the GUI binary.
struct GuiConvertOcrAssistant;

impl GuiConvertOcrAssistant {
    fn request(
        languages: &str,
        helper: Option<&Path>,
        tessdata: Option<&Path>,
        dpi: u32,
    ) -> OcrRequest {
        OcrRequest {
            languages: languages.to_owned(),
            helper: helper.map(Path::to_path_buf),
            tessdata: tessdata.map(Path::to_path_buf),
            dpi,
        }
    }
}

impl ConvertOcrAssistant for GuiConvertOcrAssistant {
    fn add_searchable_layer(
        &self,
        pdf_bytes: &[u8],
        languages: &str,
        helper: Option<&Path>,
        tessdata: Option<&Path>,
        dpi: u32,
        deterministic: bool,
    ) -> Result<Vec<u8>> {
        let request = Self::request(languages, helper, tessdata, dpi);
        let run = GuiOcrAssistant.add_searchable_layer(pdf_bytes, &request, deterministic)?;
        Ok(run.pdf_bytes)
    }

    fn add_searchable_layer_with_progress(
        &self,
        pdf_bytes: &[u8],
        languages: &str,
        helper: Option<&Path>,
        tessdata: Option<&Path>,
        dpi: u32,
        deterministic: bool,
        observer: &mut dyn ConversionObserver,
    ) -> Result<Vec<u8>> {
        let request = Self::request(languages, helper, tessdata, dpi);
        let run = GuiOcrAssistant.add_searchable_layer_with_progress(
            pdf_bytes,
            &request,
            deterministic,
            observer,
        )?;
        Ok(run.pdf_bytes)
    }
}

/// Editable state of the PDF Convert panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertForm {
    input: String,
    format: String,
    pages: String,
    pdfa_profile: String,
    dpi: u32,
    jpeg_quality: u8,
    ocr: bool,
    ocr_lang: String,
    ocr_helper: String,
    ocr_tessdata: String,
    ocr_dpi: u32,
    out: String,
    out_dir: String,
    overwrite: bool,
    dry_run: bool,
}

impl Default for ConvertForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            format: ConvertFormat::Docx.as_str().to_owned(),
            pages: ConvertPageSelection::All.as_str().to_owned(),
            pdfa_profile: PdfaProfile::A2b.as_str().to_owned(),
            dpi: 200,
            jpeg_quality: 85,
            ocr: false,
            ocr_lang: "eng".to_owned(),
            ocr_helper: String::new(),
            ocr_tessdata: String::new(),
            ocr_dpi: 300,
            out: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
        }
    }
}

impl ConvertForm {
    /// Build the shared conversion task from the form's values.
    ///
    /// # Errors
    /// Usage error for malformed numeric values, ranges or format names.
    fn build_task(&self) -> Result<ConvertTask> {
        let mut options = ConvertOptions::new(ConvertFormat::parse(&self.format)?);
        options.pages = ConvertPageSelection::parse(&self.pages)?;
        options.pdfa_profile = PdfaProfile::parse(&self.pdfa_profile)?;
        options.dpi = self.dpi;
        options.jpeg_quality = self.jpeg_quality;
        options.ocr = self.ocr;
        options.ocr_lang.clone_from(&self.ocr_lang);
        options.ocr_helper = optional_convert_path(&self.ocr_helper);
        options.ocr_tessdata = optional_convert_path(&self.ocr_tessdata);
        options.ocr_dpi = self.ocr_dpi;
        options.validate()?;
        let mut task = ConvertTask::new(PathBuf::from(self.input.trim()), options);
        task.output = optional_convert_path(&self.out);
        Ok(task)
    }

    /// Global operation context mirroring the form's checkboxes.
    #[must_use]
    fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: optional_convert_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            ..OperationContext::new()
        }
    }

    /// Equivalent CLI argv tokens for this form (the equivalence seam).
    #[must_use]
    fn cli_args(&self) -> Vec<String> {
        let mut args = vec![self.format.clone(), self.input.clone()];
        if self.pages != ConvertPageSelection::All.as_str() {
            args.extend(["--pages".to_owned(), self.pages.clone()]);
        }
        args.extend([
            "--pdfa-profile".to_owned(),
            self.pdfa_profile.clone(),
            "--dpi".to_owned(),
            self.dpi.to_string(),
            "--jpeg-quality".to_owned(),
            self.jpeg_quality.to_string(),
        ]);
        // Every OCR flag implies `--ocr` in the CLI grammar. Emitting them
        // unconditionally would make `ocr=false` impossible to encode, so all
        // OCR arguments are emitted only while OCR is enabled.
        if self.ocr {
            args.push("--ocr".to_owned());
            args.extend(["--ocr-lang".to_owned(), self.ocr_lang.clone()]);
            args.extend(["--ocr-dpi".to_owned(), self.ocr_dpi.to_string()]);
            if let Some(helper) = optional_convert_path(&self.ocr_helper) {
                args.extend(["--ocr-helper".to_owned(), helper.display().to_string()]);
            }
            if let Some(tessdata) = optional_convert_path(&self.ocr_tessdata) {
                args.extend(["--ocr-tessdata".to_owned(), tessdata.display().to_string()]);
            }
        }
        if let Some(out) = optional_convert_path(&self.out) {
            args.extend(["--out".to_owned(), out.display().to_string()]);
        }
        args
    }
}

fn optional_convert_path(text: &str) -> Option<PathBuf> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// RAII temporary directory with an unpredictable name.
struct CreateTempDir {
    path: PathBuf,
}

impl CreateTempDir {
    fn new(label: &str) -> Result<Self> {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let nonce = RandomState::new().build_hasher().finish();
        let path = mpdfu_runtime::config::temp_dir().join(format!(
            "mpdfu-{label}-{}-{nanos}-{nonce:016x}",
            std::process::id()
        ));
        // i18n-exempt: internal diagnostic, not user-visible UI copy
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            // i18n-exempt: internal diagnostic, not user-visible UI copy
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    MpdfuError::internal(format!("cannot create Create workspace: {err}"))
                })?;
            }
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                // i18n-exempt: internal diagnostic, not user-visible UI copy
                .map_err(|err| {
                    MpdfuError::internal(format!("cannot create Create workspace: {err}"))
                })?;
        }
        #[cfg(not(unix))]
        {
            // i18n-exempt: internal diagnostic, not user-visible UI copy
            std::fs::create_dir_all(&path).map_err(|err| {
                MpdfuError::internal(format!("cannot create Create workspace: {err}"))
            })?;
        }
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CreateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct ImageObserver {
    ctx: JobContext,
}

impl ConversionObserver for ImageObserver {
    fn progress(&mut self, done: u32, total: u32, stage: &str) {
        self.ctx.progress(done, total);
        if !stage.is_empty() {
            self.ctx.message(stage);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

/// The Create screen.
#[derive(Debug)]
pub struct ConversionScreen {
    spec: ScreenSpec,
    tab: CreateTab,
    image: Image2PdfForm,
    scan: ScanForm,
    convert: ConvertForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedResult>,
    outcome: Option<CommandOutcome>,
    error: Option<ErrorReport>,
    cancelled: bool,
    preview: String,
    devices: Vec<ScannerDevice>,
    status: String,
    selected_image: usize,
    image_path_entry: String,
    scan_preview: String,
    image_preview_texture: Option<PreviewTexture>,
    scan_preview_bytes: Option<Vec<u8>>,
    scan_preview_texture: Option<PreviewTexture>,
    scan_preview_slot: Option<Arc<Mutex<Option<Vec<u8>>>>>,
}

impl ConversionScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        let scan = match load_preferences_from_env() {
            Ok(prefs) => ScanForm::from_preferences(&prefs),
            Err(_) => ScanForm::default(),
        };
        Self {
            spec,
            tab: CreateTab::Image,
            image: Image2PdfForm::default(),
            scan,
            convert: ConvertForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            outcome: None,
            error: None,
            cancelled: false,
            preview: String::new(),
            devices: Vec::new(),
            status: String::new(),
            selected_image: 0,
            image_path_entry: String::new(),
            scan_preview: String::new(),
            image_preview_texture: None,
            scan_preview_bytes: None,
            scan_preview_texture: None,
            scan_preview_slot: None,
        }
    }

    /// The spec this screen was registered with.
    #[must_use]
    pub fn spec(&self) -> ScreenSpec {
        self.spec
    }

    /// The editable image form (exposed for headless tests).
    #[must_use]
    pub fn image_form(&self) -> &Image2PdfForm {
        &self.image
    }

    /// The editable scanner form (exposed for headless tests).
    #[must_use]
    pub fn scan_form(&self) -> &ScanForm {
        &self.scan
    }

    /// Mutable image form access for integration code.
    pub fn image_form_mut(&mut self) -> &mut Image2PdfForm {
        &mut self.image
    }

    /// Mutable scanner form access for integration code.
    pub fn scan_form_mut(&mut self) -> &mut ScanForm {
        &mut self.scan
    }

    /// The editable Convert form (exposed for headless tests).
    #[must_use]
    pub fn convert_form(&self) -> &ConvertForm {
        &self.convert
    }

    /// Mutable Convert form access for integration code.
    pub fn convert_form_mut(&mut self) -> &mut ConvertForm {
        &mut self.convert
    }

    /// Whether a job is currently active.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    #[allow(
        clippy::redundant_closure_for_method_calls,
        reason = "optional_borrow_of_job_status"
    )]
    fn poll_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(|job| job.status()) else {
            return;
        };
        if !status.is_terminal() {
            return;
        }
        let result = self
            .shared
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.job = None;
        match result {
            Some(Ok(outcome)) => {
                self.scan_preview = captured_preview(&outcome);
                self.scan_preview_bytes = self
                    .scan_preview_slot
                    .take()
                    .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
                self.scan_preview_texture = None;
                self.outcome = Some(outcome);
                self.error = None;
                self.cancelled = false;
            }
            Some(Err(err)) => {
                let _ = self.scan_preview_slot.take();
                self.scan_preview.clear();
                self.scan_preview_bytes = None;
                self.scan_preview_texture = None;
                self.outcome = None;
                if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled {
                    self.cancelled = true;
                    self.error = None;
                } else {
                    self.cancelled = false;
                    self.error = Some(ErrorReport::from_error(&err, t(TextId::CREATE_TITLE)));
                }
            }
            None => {
                self.outcome = None;
                self.error = None;
            }
        }
        if status == JobStatus::Cancelled {
            self.cancelled = true;
        }
    }

    fn finish_worker(ctx: JobContext, slot: &SharedResult, result: Result<CommandOutcome>) {
        let cancelled = matches!(
            &result,
            Err(err) if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled
        );
        let succeeded = result.is_ok();
        let detail = result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(result);
        }
        if cancelled {
            ctx.cancelled();
        } else if succeeded {
            ctx.succeed();
        } else {
            ctx.fail(detail);
        }
    }

    fn start_image(&mut self) {
        let context = self.image.operation_context();
        let args = self.image.cli_args();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t(TextId::CREATE_JOB_IMAGE);
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = ImageObserver { ctx };
            let result = (|| -> Result<CommandOutcome> {
                let (task, explicit_out) = cli::parse_image_args(&args)?;
                let assistant = GuiOcrAssistant;
                let ocr: Option<&dyn OcrAssistant> =
                    task.ocr.as_ref().map(|_| &assistant as &dyn OcrAssistant);
                let built = build_document_with(&task, &context, ocr, &mut observer)?;
                let output = plan_image_output(&task, explicit_out.as_deref(), &context)?;
                let write = context.write_output(&output, &built.bytes)?;
                let pages = u32::try_from(built.placements.len()).unwrap_or(u32::MAX);
                Ok(CommandOutcome::new(t_args(
                    TextId::CREATE_IMAGE_SUMMARY,
                    &[("pages", &pages.to_string())],
                ))
                .inputs(task.inputs.clone())
                .outputs(vec![output.clone()])
                .detail(t_args(
                    TextId::CREATE_IMAGE_DETAIL,
                    &[
                        ("output", &output.display().to_string()),
                        ("mode", write.as_str()),
                    ],
                ))
                .data(serde_json::json!({
                    "output": output.display().to_string(),
                    "pages": pages,
                    "ocr": task.ocr.is_some(),
                })))
            })();
            let ImageObserver { ctx } = observer;
            Self::finish_worker(ctx, &worker_slot, result);
        });
        self.shared = Some(shared);
        self.job = Some(id);
        self.outcome = None;
        self.error = None;
        self.cancelled = false;
    }

    fn start_scan(&mut self) {
        let backend = match backend_by_id(&self.scan.backend) {
            Ok(backend) => backend,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::CREATE_TITLE)));
                return;
            }
        };
        self.start_scan_with_backend(backend);
    }

    fn start_scan_with_backend(&mut self, backend: Box<dyn ScannerBackend>) {
        let task: ScanTask = match self.scan.build_task() {
            Ok(task) => task,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::CREATE_TITLE)));
                self.outcome = None;
                return;
            }
        };
        let context = self.scan.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let preview_slot: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let preview_worker = Arc::clone(&preview_slot);
        let label = t(TextId::CREATE_JOB_SCAN);
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = (|| -> Result<CommandOutcome> {
                let assistant = GuiOcrAssistant;
                let ocr: Option<&dyn OcrAssistant> =
                    task.ocr.as_ref().map(|_| &assistant as &dyn OcrAssistant);
                let mut built = run_scan(&task, &context, backend.as_ref(), &mut observer, ocr)?;
                let preview_png = built.outcome.preview_png.take();
                if let Ok(mut guard) = preview_worker.lock() {
                    *guard = preview_png;
                }
                let output = plan_scan_output(&task, &context)?;
                let write = context.write_output(&output, &built.bytes)?;
                let outcome = built.outcome;
                let warnings = outcome.warnings.clone();
                let command = CommandOutcome::new(t_args(
                    TextId::CREATE_RESULT_SUMMARY,
                    &[("pages", &outcome.pages.to_string())],
                ))
                .outputs(vec![output.clone()])
                .detail(t_args(
                    TextId::CREATE_RESULT_DETAIL,
                    &[
                        ("output", &output.display().to_string()),
                        ("backend", &outcome.backend),
                        ("mode", write.as_str()),
                    ],
                ))
                .data(serde_json::json!({
                    "output": output.display().to_string(),
                    "scan": outcome,
                }));
                Ok(with_result_warnings(command, &warnings))
            })();
            let JobObserver { ctx } = observer;
            Self::finish_worker(ctx, &worker_slot, result);
        });
        self.shared = Some(shared);
        self.scan_preview_slot = Some(preview_slot);
        self.scan_preview.clear();
        self.scan_preview_bytes = None;
        self.scan_preview_texture = None;
        self.job = Some(id);
        self.outcome = None;
        self.error = None;
        self.cancelled = false;
    }

    fn start_convert(&mut self) {
        let task = match self.convert.build_task() {
            Ok(task) => task,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::CREATE_TITLE)));
                self.outcome = None;
                return;
            }
        };
        let context = self.convert.operation_context();
        let format = task.options.format.as_str().to_owned();
        let source = task.input.clone();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t(TextId::CONVERT_JOB);
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = ImageObserver { ctx };
            let result = (|| -> Result<CommandOutcome> {
                let outcome = execute_convert_with_observer(
                    &task,
                    &context,
                    Some(&GuiConvertOcrAssistant),
                    &mut observer,
                )?;
                let pages = outcome
                    .data
                    .as_ref()
                    .and_then(|value| value.get("pages"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let command = CommandOutcome::new(t_args(
                    TextId::CONVERT_SUMMARY,
                    &[("pages", &pages.to_string()), ("format", &format)],
                ))
                .inputs(vec![source.clone()])
                .outputs(outcome.outputs.clone())
                .detail(t_args(
                    TextId::CONVERT_DETAIL,
                    &[
                        (
                            "output",
                            &outcome
                                .outputs
                                .first()
                                .map_or_else(String::new, |p| p.display().to_string()),
                        ),
                        ("mode", "atomic"),
                    ],
                ))
                .data(outcome.data.clone().unwrap_or(serde_json::Value::Null));
                Ok(with_result_warnings(command, &outcome.warnings))
            })();
            let ImageObserver { ctx } = observer;
            Self::finish_worker(ctx, &worker_slot, result);
        });
        self.shared = Some(shared);
        self.job = Some(id);
        self.outcome = None;
        self.error = None;
        self.cancelled = false;
    }

    fn request_cancel(&mut self) {
        if let Some(id) = self.job {
            self.jobs.request_cancel(id);
        }
    }

    fn image_paths(&self) -> Vec<PathBuf> {
        self.image
            .images
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let paths = self.image_paths();
        match build_preview(&self.image, &paths) {
            Ok(text) => {
                self.preview = text;
                self.status.clear();
            }
            Err(err) => self.status = err.to_string(),
        }
        self.image_preview_texture = None;
        if let Some(selected) = paths.get(self.selected_image.min(paths.len().saturating_sub(1)))
            && let Some(texture) = load_preview_texture(ctx, selected)
        {
            self.image_preview_texture = Some(PreviewTexture(texture));
        }
    }

    fn save_scan_settings(&mut self) {
        match self.scan.to_preferences() {
            Ok(preferences) => match save_preferences_to_env(&preferences) {
                Ok(()) => {
                    t(TextId::CREATE_SETTINGS_SAVED).clone_into(&mut self.status);
                }
                Err(err) => self.status = err.to_string(),
            },
            Err(err) => self.status = err.to_string(),
        }
    }

    fn refresh_devices(&mut self) {
        let backend = match backend_by_id(&self.scan.backend) {
            Ok(backend) => backend,
            Err(err) => {
                self.status = err.to_string();
                return;
            }
        };
        match backend.availability() {
            Ok(()) => match backend.list_devices() {
                Ok(devices) => {
                    self.devices = devices;
                    self.status.clear();
                }
                Err(err) => self.status = err.to_string(),
            },
            Err(err) => {
                self.status = format!("{} {}", err, t(TextId::CREATE_SCAN_UNAVAILABLE));
                self.devices.clear();
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one_coherent_image_form_with_ordering_and_ocr_controls"
    )]
    fn render_image_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::CREATE_IMAGE_TAB));
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_IMAGES));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.image_path_entry)
                    .desired_width(220.0)
                    .hint_text(t(TextId::CREATE_ADD_FILE_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::A11Y_CREATE_IMAGE_PATH));
            if ui.button(t(TextId::CREATE_ADD_FILE)).clicked() {
                let entry = self.image_path_entry.trim().to_owned();
                if entry.is_empty() {
                    t(TextId::CREATE_ADD_FILE_HINT).clone_into(&mut self.status);
                } else {
                    let mut paths = self.image_paths();
                    if !paths.iter().any(|path| path == Path::new(&entry)) {
                        paths.push(PathBuf::from(&entry));
                        self.selected_image = paths.len() - 1;
                    }
                    self.image.images = paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.image_path_entry.clear();
                    self.status.clear();
                }
            }
            if ui.button(t(TextId::CREATE_REMOVE_FILE)).clicked() {
                let paths = self.image_paths();
                if !paths.is_empty() {
                    self.selected_image = self.selected_image.min(paths.len() - 1);
                    let mut remaining: Vec<String> = paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect();
                    remaining.remove(self.selected_image);
                    self.image.images = remaining.join("\n");
                }
            }
        });
        let paths = self.image_paths();
        let rows = paths.len().min(12);
        egui::Grid::new("create_image_list")
            .num_columns(3)
            .show(ui, |ui| {
                let mut lines: Vec<String> =
                    paths.iter().map(|p| p.display().to_string()).collect();
                for index in 0..rows {
                    ui.selectable_value(&mut self.selected_image, index, &lines[index]);
                    if ui.button(t(TextId::CREATE_MOVE_UP)).clicked() && index > 0 {
                        lines.swap(index, index - 1);
                        self.selected_image = index - 1;
                    }
                    if ui.button(t(TextId::CREATE_MOVE_DOWN)).clicked() && index + 1 < lines.len() {
                        lines.swap(index, index + 1);
                        self.selected_image = index + 1;
                    }
                    ui.end_row();
                }
                self.image.images = lines.join("\n");
            });
        let response = ui.add(
            egui::TextEdit::multiline(&mut self.image.images)
                .desired_rows(4)
                .hint_text(t(TextId::CREATE_IMAGES_HINT)),
        );
        crate::a11y::name_text(&response, t(TextId::CREATE_IMAGES));
        ui.label(t(TextId::A11Y_CREATE_IMAGE_LIST));

        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_PAGE_SIZE));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.image.page_size).desired_width(120.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_PAGE_SIZE));
            ui.label(t(TextId::CREATE_ORIENTATION));
            ui.selectable_value(
                &mut self.image.orientation,
                "portrait".to_owned(),
                "portrait",
            );
            ui.selectable_value(
                &mut self.image.orientation,
                "landscape".to_owned(),
                "landscape",
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_MARGIN));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.image.margin).desired_width(70.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_MARGIN));
            ui.label(t(TextId::CREATE_FIT));
            for mode in ["fit", "actual", "crop"] {
                ui.selectable_value(&mut self.image.fit, mode.to_owned(), mode);
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_ACTUAL_DPI));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.image.actual_dpi).desired_width(70.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_ACTUAL_DPI));
            ui.label(t(TextId::CREATE_ORDER));
            ui.selectable_value(&mut self.image.order, "name".to_owned(), "name");
            ui.selectable_value(&mut self.image.order, "input".to_owned(), "input");
        });
        ui.checkbox(&mut self.image.ocr, t(TextId::CREATE_OCR_ENABLE));
        if self.image.ocr {
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_LANG));
                let response = ui
                    .add(egui::TextEdit::singleline(&mut self.image.ocr_lang).desired_width(90.0));
                crate::a11y::name_text(&response, t(TextId::CREATE_OCR_LANG));
                ui.label(t(TextId::CREATE_OCR_DPI));
                let response =
                    ui.add(egui::DragValue::new(&mut self.image.ocr_dpi).range(72..=600));
                crate::a11y::name_spin(&response, t(TextId::CREATE_OCR_DPI));
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_HELPER));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.image.ocr_helper).desired_width(220.0),
                );
                crate::a11y::name_text(&response, t(TextId::CREATE_OCR_HELPER));
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_TESSDATA));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.image.ocr_tessdata).desired_width(220.0),
                );
                crate::a11y::name_text(&response, t(TextId::CREATE_OCR_TESSDATA));
            });
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_OUT));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.image.out).desired_width(220.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_OUT));
            ui.label(t(TextId::CREATE_OUT_DIR));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.image.out_dir).desired_width(160.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_OUT_DIR));
        });
        ui.checkbox(&mut self.image.overwrite, t(TextId::CREATE_OVERWRITE));
        ui.checkbox(&mut self.image.dry_run, t(TextId::CREATE_DRY_RUN));
        ui.horizontal(|ui| {
            if ui.button(t(TextId::CREATE_PREVIEW)).clicked() {
                self.refresh_preview(ui.ctx());
            }
            if ui.button(t(TextId::CREATE_RUN_IMAGE)).clicked() && !self.is_running() {
                if self.image_paths().is_empty() {
                    t(TextId::CREATE_NEED_IMAGES).clone_into(&mut self.status);
                } else {
                    self.start_image();
                }
            }
        });
        if let Some(texture) = &self.image_preview_texture {
            ui.add(egui::Image::new(&texture.0).max_size(egui::vec2(160.0, 120.0)));
        }
        if !self.preview.is_empty() {
            ui.label(&self.preview);
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one_coherent_scanner_form_with_accessible_names"
    )]
    fn render_scan_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::CREATE_SCAN_TAB));
        ui.label(t(TextId::A11Y_CREATE_SCAN_SETTINGS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_BACKEND));
            let mut backend = self.scan.backend.clone();
            let response = egui::ComboBox::from_id_salt("create_backend")
                .selected_text(backend.clone())
                .show_ui(ui, |ui| {
                    for option in ["sane", "wia", "imagecapture"] {
                        ui.selectable_value(&mut backend, option.to_owned(), option);
                    }
                });
            crate::a11y::name_combo(&response.response, t(TextId::CREATE_BACKEND));
            if backend != self.scan.backend {
                self.scan.backend = backend;
                self.devices.clear();
            }
            ui.label(t(TextId::CREATE_DEVICE));
            let response = egui::ComboBox::from_id_salt("create_device")
                .selected_text(self.scan.device.clone())
                .show_ui(ui, |ui| {
                    for device in &self.devices {
                        ui.selectable_value(&mut self.scan.device, device.id.clone(), &device.name);
                    }
                });
            crate::a11y::name_combo(&response.response, t(TextId::CREATE_DEVICE));
            if ui.button(t(TextId::CREATE_LIST_DEVICES)).clicked() {
                self.refresh_devices();
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_DPI));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.scan.dpi).desired_width(70.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_DPI));
            ui.label(t(TextId::CREATE_COLOR));
            for mode in ["color", "grayscale", "monochrome"] {
                ui.selectable_value(&mut self.scan.color, mode.to_owned(), mode);
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_DUPLEX));
            for mode in ["single", "long-edge", "short-edge"] {
                ui.selectable_value(&mut self.scan.duplex, mode.to_owned(), mode);
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_SCAN_PAGE_SIZE));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.scan.page_size).desired_width(90.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_SCAN_PAGE_SIZE));
            ui.label(t(TextId::CREATE_TIMEOUT));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.scan.timeout_secs).desired_width(60.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_TIMEOUT));
            ui.label(t(TextId::CREATE_MAX_PAGES));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.scan.max_pages).desired_width(60.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_MAX_PAGES));
        });
        ui.checkbox(&mut self.scan.multi_page, t(TextId::CREATE_MULTI_PAGE));
        ui.checkbox(&mut self.scan.ocr, t(TextId::CREATE_OCR_ENABLE));
        if self.scan.ocr {
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_LANG));
                let response =
                    ui.add(egui::TextEdit::singleline(&mut self.scan.ocr_lang).desired_width(90.0));
                crate::a11y::name_text(&response, t(TextId::CREATE_OCR_LANG));
                ui.label(t(TextId::CREATE_OCR_DPI));
                let response = ui.add(egui::DragValue::new(&mut self.scan.ocr_dpi).range(72..=600));
                crate::a11y::name_spin(&response, t(TextId::CREATE_OCR_DPI));
            });
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_BASE_STEM));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.scan.base_stem).desired_width(160.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_BASE_STEM));
            ui.label(t(TextId::CREATE_OUT_DIR));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.scan.out_dir).desired_width(160.0));
            crate::a11y::name_text(&response, t(TextId::CREATE_OUT_DIR));
        });
        if ui.button(t(TextId::CREATE_SAVE_SETTINGS)).clicked() {
            self.save_scan_settings();
        }
        if self.scan_preview_texture.is_none()
            && let Some(bytes) = self.scan_preview_bytes.take()
        {
            self.scan_preview_texture = load_preview_bytes(ui.ctx(), &bytes).map(PreviewTexture);
        }
        if let Some(texture) = &self.scan_preview_texture {
            ui.add(egui::Image::new(&texture.0).max_size(egui::vec2(160.0, 120.0)));
        }
        if !self.scan_preview.is_empty() {
            ui.label(&self.scan_preview);
        }
        ui.checkbox(&mut self.scan.overwrite, t(TextId::CREATE_OVERWRITE));
        ui.checkbox(&mut self.scan.dry_run, t(TextId::CREATE_DRY_RUN));
        if ui.button(t(TextId::CREATE_RUN_SCAN)).clicked() && !self.is_running() {
            self.start_scan();
        }
        if self.devices.is_empty() && !self.status.is_empty() {
            ui.label(t(TextId::CREATE_SCAN_UNAVAILABLE));
        } else {
            let _ = &self.devices;
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one_coherent_conversion_form_with_page_profile_and_ocr_controls"
    )]
    fn render_convert_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::CONVERT_TAB));
        ui.label(t(TextId::A11Y_CONVERT_FORM));
        ui.horizontal(|ui| {
            ui.label(t(TextId::CONVERT_INPUT));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.convert.input)
                    .desired_width(300.0)
                    .hint_text(t(TextId::CONVERT_INPUT_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::CONVERT_INPUT));
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CONVERT_FORMAT));
            let format_response = egui::ComboBox::from_id_salt("convert_format")
                .selected_text(self.convert.format.clone())
                .show_ui(ui, |ui| {
                    for format in [
                        ConvertFormat::Docx,
                        ConvertFormat::Xlsx,
                        ConvertFormat::Pptx,
                        ConvertFormat::Html,
                        ConvertFormat::Rtf,
                        ConvertFormat::Txt,
                        ConvertFormat::Png,
                        ConvertFormat::Jpeg,
                        ConvertFormat::Tiff,
                        ConvertFormat::Pdfa,
                    ] {
                        let name = format.as_str().to_owned();
                        ui.selectable_value(&mut self.convert.format, name, format.as_str());
                    }
                });
            crate::a11y::name_combo(&format_response.response, t(TextId::CONVERT_FORMAT));
            ui.label(t(TextId::CONVERT_PAGES));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.convert.pages)
                    .desired_width(110.0)
                    .hint_text(t(TextId::CONVERT_PAGES_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::CONVERT_PAGES));
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CONVERT_PDFA_PROFILE));
            let response = egui::ComboBox::from_id_salt("convert_pdfa_profile")
                .selected_text(self.convert.pdfa_profile.clone())
                .show_ui(ui, |ui| {
                    for profile in [PdfaProfile::A2b, PdfaProfile::A1b, PdfaProfile::A3b] {
                        let name = profile.as_str().to_owned();
                        ui.selectable_value(&mut self.convert.pdfa_profile, name, profile.as_str());
                    }
                });
            crate::a11y::name_combo(&response.response, t(TextId::CONVERT_PDFA_PROFILE));
            ui.label(t(TextId::CONVERT_DPI));
            let response = ui.add(egui::DragValue::new(&mut self.convert.dpi).range(72..=600));
            crate::a11y::name_spin(&response, t(TextId::CONVERT_DPI));
            ui.label(t(TextId::CONVERT_JPEG_QUALITY));
            let response =
                ui.add(egui::DragValue::new(&mut self.convert.jpeg_quality).range(1..=100_u8));
            crate::a11y::name_spin(&response, t(TextId::CONVERT_JPEG_QUALITY));
        });
        ui.checkbox(&mut self.convert.ocr, t(TextId::CONVERT_OCR_ENABLE));
        if self.convert.ocr {
            ui.horizontal(|ui| {
                ui.label(t(TextId::CONVERT_OCR_LANG));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.convert.ocr_lang).desired_width(90.0),
                );
                crate::a11y::name_text(&response, t(TextId::CONVERT_OCR_LANG));
                ui.label(t(TextId::CONVERT_OCR_DPI));
                let response =
                    ui.add(egui::DragValue::new(&mut self.convert.ocr_dpi).range(72..=600));
                crate::a11y::name_spin(&response, t(TextId::CONVERT_OCR_DPI));
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::CONVERT_OCR_HELPER));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.convert.ocr_helper).desired_width(240.0),
                );
                crate::a11y::name_text(&response, t(TextId::CONVERT_OCR_HELPER));
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::CONVERT_OCR_TESSDATA));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.convert.ocr_tessdata).desired_width(240.0),
                );
                crate::a11y::name_text(&response, t(TextId::CONVERT_OCR_TESSDATA));
            });
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::CONVERT_OUT));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.convert.out).desired_width(240.0));
            crate::a11y::name_text(&response, t(TextId::CONVERT_OUT));
            ui.label(t(TextId::CONVERT_OUT_DIR));
            let response =
                ui.add(egui::TextEdit::singleline(&mut self.convert.out_dir).desired_width(160.0));
            crate::a11y::name_text(&response, t(TextId::CONVERT_OUT_DIR));
        });
        ui.checkbox(&mut self.convert.overwrite, t(TextId::CONVERT_OVERWRITE));
        ui.checkbox(&mut self.convert.dry_run, t(TextId::CONVERT_DRY_RUN));
        if ui.button(t(TextId::CONVERT_RUN)).clicked() && !self.is_running() {
            if optional_convert_path(&self.convert.input).is_none() {
                t(TextId::CONVERT_NEED_INPUT).clone_into(&mut self.status);
            } else {
                self.start_convert();
            }
        }
        ui.label(t(TextId::CONVERT_HELP_BODY));
    }

    fn render_result(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::CREATE_RESULT));
        let running = self.job.and_then(|id| self.jobs.get(id)).map(|job| {
            (
                job.status(),
                job.progress().fraction().unwrap_or(0.0),
                job.message().unwrap_or_default().to_owned(),
            )
        });
        if let Some((status, fraction, message)) = running {
            ui.add(
                egui::ProgressBar::new(fraction)
                    .text(t(TextId::CREATE_PROGRESS))
                    .desired_width(240.0),
            );
            ui.label(t(if self.tab == CreateTab::Convert {
                TextId::A11Y_CONVERT_PROGRESS
            } else {
                TextId::A11Y_CREATE_PROGRESS
            }));
            ui.label(message);
            if status.is_active() && ui.button(t(TextId::CREATE_CANCEL)).clicked() {
                self.request_cancel();
            }
        } else if self.cancelled {
            ui.label(t(TextId::CREATE_CANCELLED));
        } else if !self.status.is_empty() {
            ui.label(&self.status);
        } else if let Some(outcome) = &self.outcome {
            ui.label(t_args(
                TextId::CREATE_DONE,
                &[("summary", &outcome.summary)],
            ));
            if outcome.outputs.is_empty() {
                ui.label(t(TextId::CREATE_NO_OUTPUTS));
            } else {
                for path in &outcome.outputs {
                    ui.label(path.display().to_string());
                }
            }
            if !outcome.warnings.is_empty() {
                ui.label(t(TextId::CREATE_WARNINGS));
                for warning in &outcome.warnings {
                    ui.label(warning);
                }
            }
        } else {
            ui.label(t(TextId::CREATE_IDLE));
        }
        if let Some(error) = &self.error {
            ui.label(t(error.title));
            ui.label(&error.cause);
            ui.label(&error.next_action);
        }
    }

    fn render_help(&self, ui: &mut egui::Ui) {
        ui.separator();
        if self.tab == CreateTab::Convert {
            ui.heading(t(TextId::CONVERT_HELP_TITLE));
            ui.label(t(TextId::CONVERT_HELP_BODY));
        } else {
            ui.heading(t(TextId::CREATE_HELP_TITLE));
            ui.label(t(TextId::CREATE_HELP_BODY));
        }
    }
}

fn load_preview_texture(ctx: &egui::Context, path: &Path) -> Option<egui::TextureHandle> {
    let decoded = image::open(path).ok()?;
    let thumb = decoded.thumbnail(160, 120).to_rgba8();
    let width = usize::try_from(thumb.width()).ok()?;
    let height = usize::try_from(thumb.height()).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([width, height], thumb.as_raw());
    Some(ctx.load_texture("create_image_preview", color, egui::TextureOptions::LINEAR))
}

fn load_preview_bytes(ctx: &egui::Context, bytes: &[u8]) -> Option<egui::TextureHandle> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let thumb = decoded.thumbnail(160, 120).to_rgba8();
    let width = usize::try_from(thumb.width()).ok()?;
    let height = usize::try_from(thumb.height()).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([width, height], thumb.as_raw());
    Some(ctx.load_texture("create_scan_preview", color, egui::TextureOptions::LINEAR))
}

fn captured_preview(outcome: &CommandOutcome) -> String {
    let Some(data) = outcome.data.as_ref() else {
        return String::new();
    };
    let Some(scan) = data.get("scan") else {
        return String::new();
    };
    let pages = scan["captured_pages"].as_array().map_or(0, Vec::len);
    let geometry = scan["placements"].as_array().map_or(0, Vec::len);
    if pages == 0 {
        return String::new();
    }
    t_args(
        TextId::CREATE_SCAN_PREVIEW_TEXT,
        &[
            ("pages", &pages.to_string()),
            ("geometry", &geometry.to_string()),
        ],
    )
}

fn with_result_warnings(mut outcome: CommandOutcome, warnings: &[String]) -> CommandOutcome {
    for warning in warnings {
        outcome = outcome.warning(warning.clone());
    }
    outcome
}

fn build_preview(form: &Image2PdfForm, paths: &[PathBuf]) -> Result<String> {
    if paths.is_empty() {
        return Err(MpdfuError::usage(t(TextId::CREATE_NEED_IMAGES)));
    }
    let task: Image2PdfTask = form.build_task()?;
    task.validate()?;
    let mut count = 0_u32;
    for path in paths {
        count = count.saturating_add(mpdfu_conversion::image_page_count(path)?);
    }
    Ok(t_args(
        TextId::CREATE_PREVIEW_TEXT,
        &[
            ("pages", &count.to_string()),
            (
                "summary",
                &format!(
                    "{} / {} / {}",
                    task.layout.page.as_str(),
                    task.layout.orientation.as_str(),
                    task.layout.fit.as_str()
                ),
            ),
        ],
    ))
}

impl ScreenView for ConversionScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        ui.heading(t(TextId::CREATE_TITLE));
        ui.label(t(TextId::CREATE_SUBTITLE));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, CreateTab::Image, t(TextId::CREATE_IMAGE_TAB));
            ui.selectable_value(&mut self.tab, CreateTab::Scan, t(TextId::CREATE_SCAN_TAB));
            ui.selectable_value(&mut self.tab, CreateTab::Convert, t(TextId::CONVERT_TAB));
        });
        ui.separator();
        match self.tab {
            CreateTab::Image => self.render_image_panel(ui),
            CreateTab::Scan => self.render_scan_panel(ui),
            CreateTab::Convert => self.render_convert_panel(ui),
        }
        ui.separator();
        self.render_result(ui);
        self.render_help(ui);
    }
}

/// Shared seam: build a task from the GUI form and compare it with the task
/// parsed from the equivalent CLI argv. Used by the equivalence tests.
#[must_use]
pub fn form_task_and_cli_task(form: &Image2PdfForm) -> Option<(Image2PdfTask, Image2PdfTask)> {
    let from_form = form.build_task().ok()?;
    let args = form.cli_args();
    let (from_cli, _) = cli::parse_image_args(&args).ok()?;
    Some((from_form, from_cli))
}

/// Shared seam: the Convert form's task compared with the task parsed from
/// equivalent CLI argv. Used by the CLI/GUI equivalence tests.
#[must_use]
pub fn convert_form_task_and_cli_task(form: &ConvertForm) -> Option<(ConvertTask, ConvertTask)> {
    let from_form = form.build_task().ok()?;
    let from_cli = cli::parse_convert_args(&form.cli_args()).ok()?;
    Some((from_form, from_cli))
}

#[cfg(test)]
mod tests {
    use super::{
        ConversionScreen, CreateTab, build_preview, form_task_and_cli_task, load_preview_bytes,
        load_preview_texture, with_result_warnings,
    };
    use crate::a11y::test_support::{
        assert_named_role, assert_reached, assert_toggled, render_frames,
    };
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};
    use eframe::egui;
    use image::ImageEncoder as _;
    use mpdfu_conversion::scanner::{
        CaptureObserver, CaptureSettings, ScannerBackend, ScannerCapabilities, ScannerDevice,
    };
    use mpdfu_conversion::{OcrAssistant, OcrRequest, build_document};
    use mpdfu_runtime::ScreenSpec;
    use std::io::Write as _;
    use std::process::Command;
    use std::sync::Mutex;

    static OCR_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[derive(Debug)]
    struct NoticeBackend;

    impl ScannerBackend for NoticeBackend {
        fn id(&self) -> &'static str {
            "sane"
        }

        fn label(&self) -> String {
            "test scanner".to_owned()
        }

        fn availability(&self) -> mpdfu_runtime::Result<()> {
            Ok(())
        }

        fn list_devices(&self) -> mpdfu_runtime::Result<Vec<ScannerDevice>> {
            Ok(vec![ScannerDevice {
                id: "notice-test".to_owned(),
                name: "Notice test scanner".to_owned(),
                backend: "sane".to_owned(),
            }])
        }

        fn capabilities(&self, _device_id: &str) -> mpdfu_runtime::Result<ScannerCapabilities> {
            Ok(ScannerCapabilities {
                max_pages: 100,
                ..ScannerCapabilities::default()
            })
        }

        fn acquire(
            &self,
            _device_id: &str,
            _settings: &CaptureSettings,
            out_dir: &std::path::Path,
            observer: &mut dyn CaptureObserver,
            warnings: &mut Vec<String>,
        ) -> mpdfu_runtime::Result<Vec<std::path::PathBuf>> {
            let path = out_dir.join("page-001.png");
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&[255_u8; 16], 2, 2, image::ExtendedColorType::Rgba8)
                .map_err(|err| mpdfu_runtime::MpdfuError::internal(err.to_string()))?;
            std::fs::write(&path, png)
                .map_err(|err| mpdfu_runtime::MpdfuError::input_io(&path, &err))?;
            warnings.push("scanner setting: resolution=unsupported;using=200".to_owned());
            observer.progress(1, 1, "page acquired");
            Ok(vec![path])
        }
    }

    fn spec() -> ScreenSpec {
        ScreenSpec {
            id: "conversion",
            title: "Convert",
            about: "Convert documents between supported formats",
        }
    }

    #[test]
    fn create_screen_registers_and_renders_headlessly() {
        let mut registry = ScreenRegistry::new();
        super::register(&mut registry);
        assert!(registry.create("conversion").is_some());
        let context = egui::Context::default();
        let mut actions = Vec::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(mut screen) = registry.create("conversion") {
                    let mut screen_ctx = ScreenContext {
                        locale: &Locale::from_tag("en-US"),
                        active_document: None,
                        actions: &mut actions,
                    };
                    screen.render(ui, &mut screen_ctx);
                }
            });
        });
        assert!(actions.is_empty());
    }

    /// Every conversion workspace (Create image, Create scan, Convert)
    /// exposes its tab, action buttons and toggles to AccessKit, and Tab
    /// reaches the primary action. This is one test per workspace, not one
    /// per screen.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts names, roles, states and focus across all conversion workspaces"
    )]
    fn conversion_workspaces_expose_names_roles_states_and_focus() {
        let button = egui::accesskit::Role::Button;
        let unchecked = egui::accesskit::Toggled::False;
        let cases: &[(CreateTab, &[TextId], &[TextId], TextId)] = &[
            (
                CreateTab::Image,
                &[
                    TextId::CREATE_ADD_FILE,
                    TextId::CREATE_REMOVE_FILE,
                    TextId::CREATE_MOVE_UP,
                    TextId::CREATE_MOVE_DOWN,
                    TextId::CREATE_PREVIEW,
                    TextId::CREATE_RUN_IMAGE,
                ],
                &[
                    TextId::CREATE_OVERWRITE,
                    TextId::CREATE_DRY_RUN,
                    TextId::CREATE_OCR_ENABLE,
                ],
                TextId::CREATE_RUN_IMAGE,
            ),
            (
                CreateTab::Scan,
                &[
                    TextId::CREATE_LIST_DEVICES,
                    TextId::CREATE_SAVE_SETTINGS,
                    TextId::CREATE_RUN_SCAN,
                ],
                &[TextId::CREATE_OVERWRITE, TextId::CREATE_DRY_RUN],
                TextId::CREATE_RUN_SCAN,
            ),
            (
                CreateTab::Convert,
                &[TextId::CONVERT_RUN],
                &[
                    TextId::CONVERT_OVERWRITE,
                    TextId::CONVERT_DRY_RUN,
                    TextId::CONVERT_OCR_ENABLE,
                ],
                TextId::CONVERT_RUN,
            ),
        ];
        for (tab, buttons, toggles, action) in cases {
            let mut screen = ConversionScreen::new(spec());
            screen.tab = *tab;
            if *tab == CreateTab::Image {
                // Two rows make the reorder/remove controls real widgets.
                screen.image.images = "first.png\nsecond.png".to_owned();
            }
            let locale = Locale::from_tag("en-US");
            let mut actions = Vec::new();
            let snapshot = render_frames(120, |ui| {
                let mut context = ScreenContext {
                    locale: &locale,
                    active_document: None,
                    actions: &mut actions,
                };
                screen.render(ui, &mut context);
            });
            // Mutation guard: the action label is bundle-provided.
            assert_ne!(t(*action), action.key());
            for tab_id in [
                TextId::CREATE_IMAGE_TAB,
                TextId::CREATE_SCAN_TAB,
                TextId::CONVERT_TAB,
            ] {
                assert_named_role(&snapshot, t(tab_id), button);
            }
            for id in *buttons {
                assert_named_role(&snapshot, t(*id), button);
            }
            for id in *toggles {
                assert_toggled(&snapshot, t(*id), unchecked);
            }
            if *tab == CreateTab::Scan {
                assert_toggled(
                    &snapshot,
                    t(TextId::CREATE_MULTI_PAGE),
                    egui::accesskit::Toggled::True,
                );
            }
            if *tab == CreateTab::Image {
                assert_named_role(
                    &snapshot,
                    t(TextId::CREATE_IMAGES),
                    egui::accesskit::Role::MultilineTextInput,
                );
            }
            if *tab == CreateTab::Convert {
                for id in [TextId::CONVERT_INPUT, TextId::CONVERT_PAGES] {
                    assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
                }
                assert_named_role(
                    &snapshot,
                    t(TextId::CONVERT_FORMAT),
                    egui::accesskit::Role::ComboBox,
                );
            }
            assert!(
                snapshot.has_text(t(TextId::CREATE_TITLE)),
                "the screen heading must be exposed; labels: {:?}",
                snapshot.labels()
            );
            assert_reached(&snapshot, t(*action));
            assert_reached(&snapshot, t(TextId::CONVERT_TAB));
            assert!(
                snapshot.interactive_roles().len() >= 2,
                "{tab:?} must expose named interactive controls; got {:?}",
                snapshot.interactive_roles()
            );
        }
    }

    #[test]
    fn create_forms_defaults_and_strings_are_stable() {
        let screen = ConversionScreen::new(spec());
        assert_eq!(screen.tab, CreateTab::Image);
        assert_eq!(screen.image_form().page_size, "a4");
        assert_eq!(screen.image_form().margin, "36");
        assert!(!screen.image_form().ocr);
        assert_eq!(screen.scan_form().dpi, "300");
        assert!(screen.scan_form().multi_page);
        assert!(t(TextId::CREATE_TITLE).contains("Create"));
        assert!(t(TextId::A11Y_CREATE_PROGRESS).contains("progress"));
    }

    #[test]
    fn scan_setting_warnings_reach_the_gui_result() {
        let warning = "scanner setting: duplex=unsupported".to_owned();
        let result = with_result_warnings(
            mpdfu_runtime::CommandOutcome::new("scan complete"),
            std::slice::from_ref(&warning),
        );
        assert_eq!(result.warnings, vec![warning]);
    }

    #[test]
    fn scan_controller_surfaces_backend_setting_warnings_in_gui_result()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let out_dir = dir.path().join("out");
        std::fs::create_dir_all(&out_dir)?;
        let mut screen = ConversionScreen::new(spec());
        screen.scan.backend = "sane".to_owned();
        screen.scan.out_dir = out_dir.display().to_string();
        screen.scan.base_stem = "notice-test".to_owned();
        screen.start_scan_with_backend(Box::new(NoticeBackend));

        let started = std::time::Instant::now();
        while screen.job.is_some() {
            screen.poll_job();
            if started.elapsed() > std::time::Duration::from_secs(5) {
                return Err("the GUI scan job did not finish".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let result = screen
            .outcome
            .as_ref()
            .ok_or("the GUI scan had no result")?;
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("resolution=unsupported")),
            "the helper setting warning should be visible in the GUI result"
        );
        assert_eq!(std::fs::read_dir(out_dir)?.count(), 1);
        Ok(())
    }

    #[test]
    fn image_and_scan_previews_render_real_thumbnails_and_count_tiff_pages()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let tiff_path = dir.path().join("two-pages.tiff");
        let file = std::fs::File::create(&tiff_path)?;
        let mut encoder = tiff::encoder::TiffEncoder::new(file)?;
        encoder.write_image::<tiff::encoder::colortype::RGB8>(
            2,
            2,
            &[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0],
        )?;
        encoder.write_image::<tiff::encoder::colortype::RGB8>(
            2,
            2,
            &[0, 0, 0, 255, 255, 255, 10, 20, 30, 40, 50, 60],
        )?;
        drop(encoder);

        let form = mpdfu_conversion::Image2PdfForm {
            images: tiff_path.display().to_string(),
            ..mpdfu_conversion::Image2PdfForm::default()
        };
        let summary = build_preview(&form, &[tiff_path.clone()])?;
        assert!(summary.starts_with("2 page(s):"), "summary: {summary}");

        let context = egui::Context::default();
        let image_texture =
            load_preview_texture(&context, &tiff_path).ok_or("image preview did not decode")?;
        assert!(image_texture.size_vec2().x <= 160.0);
        assert!(image_texture.size_vec2().y <= 120.0);

        let source =
            image::RgbImage::from_raw(2, 2, vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0])
                .ok_or("invalid preview fixture")?;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(
            source.as_raw(),
            source.width(),
            source.height(),
            image::ExtendedColorType::Rgb8,
        )?;
        let scan_texture =
            load_preview_bytes(&context, &png).ok_or("scan preview did not decode")?;
        assert!(scan_texture.size_vec2().x <= 160.0);
        assert!(scan_texture.size_vec2().y <= 120.0);
        Ok(())
    }

    #[test]
    fn gui_image_form_and_cli_args_build_equivalent_tasks() {
        let Ok(temp) = tempfile::tempdir() else {
            return;
        };
        let mut image_bytes = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut image_bytes);
        let _ = encoder.write_image(
            &[
                40_u8, 60, 80, 255, 90, 110, 130, 255, 20, 40, 60, 255, 200, 210, 220, 255,
            ],
            2,
            2,
            image::ExtendedColorType::Rgba8,
        );
        let first = temp.path().join("a.png");
        let second = temp.path().join("b.png");
        if std::fs::write(&first, &image_bytes).is_err()
            || std::fs::write(&second, &image_bytes).is_err()
        {
            return;
        }
        let screen = ConversionScreen::new(spec());
        let mut form = screen.image_form().clone();
        form.images = format!("{}\n{}\n", first.display(), second.display());
        form.page_size = "letter".to_owned();
        form.orientation = "landscape".to_owned();
        form.fit = "crop".to_owned();
        let Some((from_form, from_cli)) = form_task_and_cli_task(&form) else {
            return;
        };
        assert_eq!(from_form.layout, from_cli.layout);
        assert_eq!(from_form.inputs, from_cli.inputs);
        assert_eq!(from_form.ocr, from_cli.ocr);
        let context = mpdfu_runtime::OperationContext {
            deterministic: true,
            ..mpdfu_runtime::OperationContext::new()
        };
        let from_form_pdf = match build_document(&from_form, &context, None) {
            Ok(built) => built.bytes,
            Err(_) => return,
        };
        let from_cli_pdf = match build_document(&from_cli, &context, None) {
            Ok(built) => built.bytes,
            Err(_) => return,
        };
        assert_eq!(
            from_form_pdf, from_cli_pdf,
            "GUI and CLI options must produce the same PDF bytes"
        );
    }

    fn local_helper() -> Option<std::path::PathBuf> {
        if let Some(explicit) = std::env::var_os("MPDFU_TESSERACT") {
            return Some(std::path::PathBuf::from(explicit));
        }
        let path = std::env::var_os("PATH")?;
        for directory in std::env::split_paths(&path) {
            for name in ["tesseract", "tesseract.exe"] {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn text_pdf_bytes() -> Vec<u8> {
        let content = "BT /F1 28 Tf 1 0 0 1 48 420 Tm (HELLO CREATE) Tj ET\n";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            let _ = writeln!(out, "{} 0 obj", index + 1);
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        let _ = writeln!(out, "xref\n0 6\n0000000000 65535 f ");
        for offset in &offsets {
            let _ = writeln!(out, "{offset:010} 00000 n ");
        }
        let _ = write!(
            out,
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        );
        out
    }

    #[test]
    fn gui_ocr_assistant_uses_the_ocr_domain_not_the_gui_binary()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = OCR_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let helper = local_helper().ok_or("no local OCR helper found; set MPDFU_TESSERACT")?;
        let dir = tempfile::tempdir()?;
        let text_doc = mpdfu_engine::Document::open_from_bytes(&text_pdf_bytes(), None)?;
        let rendered = text_doc.render_page(1, &mpdfu_engine::RenderOptions::new(300.0))?;
        let image_path = dir.path().join("ocr-input.png");
        let png = image::codecs::png::PngEncoder::new(std::fs::File::create(&image_path)?);
        png.write_image(
            &rendered.rgba8,
            rendered.width_px,
            rendered.height_px,
            image::ExtendedColorType::Rgba8,
        )?;
        let mut source = mpdfu_engine::PdfEngine::new().image_to_document(&image_path, 300.0)?;
        let bytes = source.to_bytes()?;
        let request = OcrRequest {
            helper: Some(helper),
            ..OcrRequest::default()
        };
        let run = super::GuiOcrAssistant.add_searchable_layer(&bytes, &request, true)?;
        assert!(!run.pdf_bytes.is_empty(), "OCR returned no PDF");
        let content = b"3 Tr";
        assert!(
            run.pdf_bytes.windows(content.len()).any(|w| w == content),
            "the GUI OCR path must add an invisible text layer"
        );
        let document = mpdfu_engine::Document::open_from_bytes(&run.pdf_bytes, None)?;
        assert!(
            document.find_text_region(1, "HELLO")?.is_some(),
            "the expected word must be searchable"
        );
        Ok(())
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "the test drives one complete GUI job through live child cancellation"
    )]
    fn create_job_cancel_via_job_manager_stops_cleanly() -> Result<(), Box<dyn std::error::Error>> {
        let _guard = OCR_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir()?;
        let out_dir = dir.path().join("out");
        std::fs::create_dir_all(&out_dir)?;
        let image_path = dir.path().join("input.png");
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(
            &[255_u8; 16],
            2,
            2,
            image::ExtendedColorType::Rgba8,
        )?;
        std::fs::write(&image_path, &png)?;
        let helper = if cfg!(windows) {
            dir.path().join("fake_ocr.exe")
        } else {
            dir.path().join("fake_ocr")
        };
        let marker = dir.path().join("helper.started");
        let finished = dir.path().join("helper.finished");
        let source = dir.path().join("fake_ocr.rs");
        std::fs::write(
            &source,
            format!(
                r#"
use std::env;
use std::fs;
use std::thread;
use std::time::Duration;
fn main() {{
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|arg| arg == "--version") {{
        println!("tesseract 5.4.0");
        return;
    }}
    if args.iter().any(|arg| arg == "tsv") {{
        let marker = std::path::PathBuf::from({:?});
        let _ = fs::write(&marker, "started");
        thread::sleep(Duration::from_secs(20));
        let _ = fs::write({:?}, "finished");
    }}
}}
"#,
                marker.display().to_string(),
                finished.display().to_string()
            ),
        )?;
        let compiled = Command::new("rustc")
            .args(["--edition=2021"])
            .arg(&source)
            .arg("-o")
            .arg(&helper)
            .status()?;
        assert!(compiled.success(), "fake OCR helper must compile");
        let tessdata = dir.path().join("tessdata");
        std::fs::create_dir_all(&tessdata)?;
        let mut eng = vec![0x18_u8, 0, 0, 0];
        eng.extend(vec![0_u8; 1024]);
        std::fs::write(tessdata.join("eng.traineddata"), eng)?;

        let mut screen = ConversionScreen::new(spec());
        screen.image.images = image_path.display().to_string();
        screen.image.out_dir = out_dir.display().to_string();
        screen.image.ocr = true;
        screen.image.ocr_dpi = 72;
        screen.image.ocr_helper = helper.display().to_string();
        screen.image.ocr_tessdata = tessdata.display().to_string();
        let before_input = std::fs::read(&image_path)?;
        let temp_root = mpdfu_runtime::config::temp_dir();
        let prefix = format!("mpdfu-ocr-{}-", std::process::id());
        let create_prefix = format!("mpdfu-create-ocr-{}-", std::process::id());
        let mut before_temps: Vec<_> = std::fs::read_dir(&temp_root)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with(&prefix) || name.starts_with(&create_prefix)
                    })
            })
            .collect();
        before_temps.sort();
        screen.start_image();
        let job = screen.job.ok_or("the Create job was not started")?;
        let startup = std::time::Instant::now();
        while !marker.is_file() {
            screen.jobs.poll();
            if let Some(entry) = screen.jobs.get(job)
                && entry.status().is_terminal()
            {
                let status = entry.status();
                let message = entry.message().unwrap_or_default().to_owned();
                screen.poll_job();
                return Err(format!(
                    "the Create job ended before reaching its live OCR child ({status:?}: {message})"
                )
                .into());
            }
            if startup.elapsed() > std::time::Duration::from_secs(60) {
                screen.request_cancel();
                let cleanup_started = std::time::Instant::now();
                while screen
                    .jobs
                    .get(job)
                    .is_some_and(|entry| entry.status().is_active())
                    && cleanup_started.elapsed() < std::time::Duration::from_secs(5)
                {
                    screen.jobs.poll();
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                return Err("the Create job never reached its live OCR child".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let progress = screen
            .jobs
            .get(job)
            .ok_or("the Create job disappeared")?
            .progress();
        assert!(
            matches!(
                progress,
                crate::model::jobs::JobProgress::Determinate { .. }
            ),
            "progress must be observed before cancellation"
        );
        screen.request_cancel();
        let cancel_started = std::time::Instant::now();
        while screen
            .jobs
            .get(job)
            .is_some_and(|entry| entry.status().is_active())
        {
            screen.jobs.poll();
            if cancel_started.elapsed() > std::time::Duration::from_secs(1) {
                return Err(
                    "the live Create job did not acknowledge cancellation within one second".into(),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let job_state = screen.jobs.get(job).ok_or("the Create job disappeared")?;
        assert_eq!(job_state.status(), crate::model::jobs::JobStatus::Cancelled);
        let cancel_latency = job_state
            .cancel_latency()
            .ok_or("JobManager did not record cancellation acknowledgement")?;
        eprintln!(
            "live GUI Create job cancellation acknowledged in {} ms",
            cancel_latency.as_millis()
        );
        assert!(
            cancel_latency < std::time::Duration::from_secs(1),
            "JobManager must record prompt cancellation acknowledgement"
        );
        screen.poll_job();
        assert!(screen.cancelled, "the screen must show the cancelled state");
        assert_eq!(
            std::fs::read_dir(&out_dir)?.count(),
            0,
            "no output on cancel"
        );
        assert_eq!(
            std::fs::read(&image_path)?,
            before_input,
            "input is unchanged"
        );
        assert!(
            !finished.exists(),
            "the OCR child must be killed, not finish"
        );
        let mut after_temps: Vec<_> = std::fs::read_dir(&temp_root)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with(&prefix) || name.starts_with(&create_prefix)
                    })
            })
            .collect();
        after_temps.sort();
        assert_eq!(
            before_temps, after_temps,
            "OCR/Create temp directories are removed"
        );
        Ok(())
    }

    #[test]
    fn scan_form_builds_a_task_with_documented_defaults() {
        let screen = ConversionScreen::new(spec());
        let task = match screen.scan_form().build_task() {
            Ok(task) => task,
            Err(err) => {
                eprintln!("unexpected error: {err}");
                return;
            }
        };
        assert_eq!(task.settings.dpi, 300);
        assert!(task.settings.multi_page);
        assert_eq!(task.settings.duplex.as_str(), "single");
        assert!(
            screen
                .scan_form()
                .cli_args()
                .contains(&"--multi-page".to_owned())
        );
    }

    #[test]
    fn convert_form_defaults_are_stable_and_documented() {
        let screen = ConversionScreen::new(spec());
        let form = screen.convert_form();
        assert_eq!(form.format, "docx");
        assert_eq!(form.pages, "all");
        assert_eq!(form.pdfa_profile, "pdfa-2b");
        assert_eq!(form.dpi, 200);
        assert_eq!(form.jpeg_quality, 85);
        assert_eq!(form.ocr_lang, "eng");
        assert!(!form.ocr);
        assert!(!form.overwrite);
        assert!(!form.dry_run);
        assert!(t(TextId::CONVERT_TAB).contains("Convert"));
        assert!(t(TextId::CONVERT_HELP_BODY).contains("best-effort"));
        assert!(t(TextId::A11Y_CONVERT_PROGRESS).contains("progress"));
    }

    #[test]
    fn convert_form_and_cli_args_build_equivalent_tasks() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let input = dir.path().join("source.pdf");
        if std::fs::write(&input, text_pdf_bytes()).is_err() {
            return;
        }
        for ocr in [false, true] {
            let screen = ConversionScreen::new(spec());
            let mut form = screen.convert_form().clone();
            form.input = input.display().to_string();
            form.format = "pdfa".to_owned();
            form.pages = "1-3,5".to_owned();
            form.pdfa_profile = "pdfa-1b".to_owned();
            form.dpi = 144;
            form.jpeg_quality = 70;
            form.ocr = ocr;
            form.ocr_lang = "eng".to_owned();
            if ocr {
                // OCR helper flags imply --ocr in the CLI grammar, so they
                // are only meaningful (and only emitted) when OCR is on.
                form.ocr_helper = dir.path().join("helper").display().to_string();
                form.ocr_tessdata = dir.path().join("tessdata").display().to_string();
            }
            let Some((from_form, from_cli)) = super::convert_form_task_and_cli_task(&form) else {
                return;
            };
            assert_eq!(from_form, from_cli, "ocr={ocr}");
            assert_eq!(from_form.options.ocr, ocr);
            assert_eq!(from_form.options.pages.as_str(), "1-3,5");
            assert_eq!(from_form.options.pdfa_profile.as_str(), "pdfa-1b");
        }
    }

    #[test]
    fn convert_panel_renders_headlessly_without_actions() {
        let context = egui::Context::default();
        let mut actions = Vec::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut screen = ConversionScreen::new(spec());
                screen.tab = CreateTab::Convert;
                let mut screen_ctx = ScreenContext {
                    locale: &Locale::from_tag("en-US"),
                    active_document: None,
                    actions: &mut actions,
                };
                screen.render(ui, &mut screen_ctx);
            });
        });
        assert!(actions.is_empty());
    }

    #[test]
    fn convert_job_writes_a_file_and_reports_it_in_the_gui()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("source.pdf");
        std::fs::write(&input, text_pdf_bytes())?;
        let out = dir.path().join("converted.txt");
        let mut screen = ConversionScreen::new(spec());
        screen.tab = CreateTab::Convert;
        screen.convert.input = input.display().to_string();
        screen.convert.format = "txt".to_owned();
        screen.convert.out = out.display().to_string();
        screen.start_convert();
        let started = std::time::Instant::now();
        while screen.job.is_some() {
            screen.poll_job();
            if started.elapsed() > std::time::Duration::from_secs(10) {
                return Err("the GUI convert job did not finish".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = std::fs::read_to_string(&out)?;
        assert!(text.contains("HELLO CREATE"), "TXT output: {text}");
        assert_eq!(
            screen.outcome.as_ref().map(|outcome| outcome.outputs.len()),
            Some(1)
        );
        Ok(())
    }
}
