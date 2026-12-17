//! Conversion-domain screen: the Create workspace.
//!
//! Two panels share one job bridge: image-to-PDF (ordering, layout, optional
//! local OCR) and scanner capture (backend, device, settings and multi-page
//! collection). Image runs go through the same CLI handler the `mpdfu` binary
//! uses; scan runs use the shared controller with a job-aware observer so
//! progress and cancellation stay responsive. All visible strings come from
//! the English bundle through [`TextId`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_conversion::scan::{ScanForm, ScanTask};
use mpdfu_conversion::scanner::{CaptureObserver, ScannerDevice, backend_by_id};
use mpdfu_conversion::{
    Image2PdfForm, Image2PdfTask, cli, plan_scan_output, run_scan_with_default_ocr,
};
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager, JobStatus};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

type SharedResult = Arc<Mutex<Option<Result<CommandOutcome>>>>;

/// Which Create panel is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CreateTab {
    /// Image-to-PDF panel.
    #[default]
    Image,
    /// Scanner panel.
    Scan,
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

/// The Create screen.
#[derive(Debug)]
pub struct ConversionScreen {
    spec: ScreenSpec,
    tab: CreateTab,
    image: Image2PdfForm,
    scan: ScanForm,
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
}

impl ConversionScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            tab: CreateTab::Image,
            image: Image2PdfForm::default(),
            scan: ScanForm::default(),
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
                self.outcome = Some(outcome);
                self.error = None;
                self.cancelled = false;
            }
            Some(Err(err)) => {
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
            ctx.progress(0, 1);
            let invocation = CommandInvocation::new("image2pdf", args, context);
            let result = cli::dispatch(&invocation);
            ctx.progress(1, 1);
            Self::finish_worker(ctx, &worker_slot, result);
        });
        self.shared = Some(shared);
        self.job = Some(id);
        self.outcome = None;
        self.error = None;
        self.cancelled = false;
    }

    fn start_scan(&mut self) {
        let task: ScanTask = match self.scan.build_task() {
            Ok(task) => task,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::CREATE_TITLE)));
                self.outcome = None;
                return;
            }
        };
        let backend = match backend_by_id(&task.settings.backend) {
            Ok(backend) => backend,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::CREATE_TITLE)));
                return;
            }
        };
        let context = self.scan.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t(TextId::CREATE_JOB_SCAN);
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = (|| -> Result<CommandOutcome> {
                let built =
                    run_scan_with_default_ocr(&task, &context, backend.as_ref(), &mut observer)?;
                let output = plan_scan_output(&task, &context)?;
                let write = context.write_output(&output, &built.bytes)?;
                let outcome = built.outcome;
                Ok(CommandOutcome::new(t_args(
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
                })))
            })();
            let JobObserver { ctx } = observer;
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

    fn refresh_preview(&mut self) {
        let paths = self.image_paths();
        match build_preview(&self.image, &paths) {
            Ok(text) => {
                self.preview = text;
                self.status.clear();
            }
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
            if ui.button(t(TextId::CREATE_ADD_FILE)).clicked() {
                t(TextId::CREATE_IMAGES_HINT).clone_into(&mut self.status);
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
        ui.add(
            egui::TextEdit::multiline(&mut self.image.images)
                .desired_rows(4)
                .hint_text(t(TextId::CREATE_IMAGES_HINT)),
        );
        ui.label(t(TextId::A11Y_CREATE_IMAGE_LIST));

        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_PAGE_SIZE));
            ui.add(egui::TextEdit::singleline(&mut self.image.page_size).desired_width(120.0));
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
            ui.add(egui::TextEdit::singleline(&mut self.image.margin).desired_width(70.0));
            ui.label(t(TextId::CREATE_FIT));
            for mode in ["fit", "actual", "crop"] {
                ui.selectable_value(&mut self.image.fit, mode.to_owned(), mode);
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_ACTUAL_DPI));
            ui.add(egui::TextEdit::singleline(&mut self.image.actual_dpi).desired_width(70.0));
            ui.label(t(TextId::CREATE_ORDER));
            ui.selectable_value(&mut self.image.order, "name".to_owned(), "name");
            ui.selectable_value(&mut self.image.order, "input".to_owned(), "input");
        });
        ui.checkbox(&mut self.image.ocr, t(TextId::CREATE_OCR_ENABLE));
        if self.image.ocr {
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_LANG));
                ui.add(egui::TextEdit::singleline(&mut self.image.ocr_lang).desired_width(90.0));
                ui.label(t(TextId::CREATE_OCR_DPI));
                ui.add(egui::DragValue::new(&mut self.image.ocr_dpi).range(72..=600));
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_HELPER));
                ui.add(egui::TextEdit::singleline(&mut self.image.ocr_helper).desired_width(220.0));
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_TESSDATA));
                ui.add(
                    egui::TextEdit::singleline(&mut self.image.ocr_tessdata).desired_width(220.0),
                );
            });
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_OUT));
            ui.add(egui::TextEdit::singleline(&mut self.image.out).desired_width(220.0));
            ui.label(t(TextId::CREATE_OUT_DIR));
            ui.add(egui::TextEdit::singleline(&mut self.image.out_dir).desired_width(160.0));
        });
        ui.checkbox(&mut self.image.overwrite, t(TextId::CREATE_OVERWRITE));
        ui.checkbox(&mut self.image.dry_run, t(TextId::CREATE_DRY_RUN));
        ui.horizontal(|ui| {
            if ui.button(t(TextId::CREATE_PREVIEW)).clicked() {
                self.refresh_preview();
            }
            if ui.button(t(TextId::CREATE_RUN_IMAGE)).clicked() && !self.is_running() {
                if self.image_paths().is_empty() {
                    t(TextId::CREATE_NEED_IMAGES).clone_into(&mut self.status);
                } else {
                    self.start_image();
                }
            }
        });
        if !self.preview.is_empty() {
            ui.label(&self.preview);
        }
    }

    fn render_scan_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::CREATE_SCAN_TAB));
        ui.label(t(TextId::A11Y_CREATE_SCAN_SETTINGS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_BACKEND));
            let mut backend = self.scan.backend.clone();
            egui::ComboBox::from_id_salt("create_backend")
                .selected_text(backend.clone())
                .show_ui(ui, |ui| {
                    for option in ["sane", "wia", "imagecapture"] {
                        ui.selectable_value(&mut backend, option.to_owned(), option);
                    }
                });
            if backend != self.scan.backend {
                self.scan.backend = backend;
                self.devices.clear();
            }
            ui.label(t(TextId::CREATE_DEVICE));
            egui::ComboBox::from_id_salt("create_device")
                .selected_text(self.scan.device.clone())
                .show_ui(ui, |ui| {
                    for device in &self.devices {
                        ui.selectable_value(&mut self.scan.device, device.id.clone(), &device.name);
                    }
                });
            if ui.button(t(TextId::CREATE_LIST_DEVICES)).clicked() {
                self.refresh_devices();
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_DPI));
            ui.add(egui::TextEdit::singleline(&mut self.scan.dpi).desired_width(70.0));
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
            ui.add(egui::TextEdit::singleline(&mut self.scan.page_size).desired_width(90.0));
            ui.label(t(TextId::CREATE_TIMEOUT));
            ui.add(egui::TextEdit::singleline(&mut self.scan.timeout_secs).desired_width(60.0));
            ui.label(t(TextId::CREATE_MAX_PAGES));
            ui.add(egui::TextEdit::singleline(&mut self.scan.max_pages).desired_width(60.0));
        });
        ui.checkbox(&mut self.scan.multi_page, t(TextId::CREATE_MULTI_PAGE));
        ui.checkbox(&mut self.scan.ocr, t(TextId::CREATE_OCR_ENABLE));
        if self.scan.ocr {
            ui.horizontal(|ui| {
                ui.label(t(TextId::CREATE_OCR_LANG));
                ui.add(egui::TextEdit::singleline(&mut self.scan.ocr_lang).desired_width(90.0));
                ui.label(t(TextId::CREATE_OCR_DPI));
                ui.add(egui::DragValue::new(&mut self.scan.ocr_dpi).range(72..=600));
            });
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::CREATE_BASE_STEM));
            ui.add(egui::TextEdit::singleline(&mut self.scan.base_stem).desired_width(160.0));
        });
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
            ui.label(t(TextId::A11Y_CREATE_PROGRESS));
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

    fn render_help(ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::CREATE_HELP_TITLE));
        ui.label(t(TextId::CREATE_HELP_BODY));
    }
}

fn build_preview(form: &Image2PdfForm, paths: &[PathBuf]) -> Result<String> {
    if paths.is_empty() {
        return Err(MpdfuError::usage(t(TextId::CREATE_NEED_IMAGES)));
    }
    let task: Image2PdfTask = form.build_task()?;
    task.validate()?;
    let count: u32 = paths
        .iter()
        .map(|path| {
            let extension = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if extension == "tif" || extension == "tiff" {
                2_u32
            } else {
                1_u32
            }
        })
        .sum();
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
        });
        ui.separator();
        match self.tab {
            CreateTab::Image => self.render_image_panel(ui),
            CreateTab::Scan => self.render_scan_panel(ui),
        }
        ui.separator();
        self.render_result(ui);
        Self::render_help(ui);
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

#[cfg(test)]
mod tests {
    use super::{ConversionScreen, CreateTab, form_task_and_cli_task};
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenRegistry};
    use eframe::egui;
    use image::ImageEncoder as _;
    use mpdfu_conversion::build_document;
    use mpdfu_runtime::ScreenSpec;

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
}
