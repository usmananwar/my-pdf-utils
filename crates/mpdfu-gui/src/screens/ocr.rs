//! OCR-domain screen: offline searchable PDFs and local language packs.
//!
//! The screen renders a form, turns it into [`mpdfu_ocr::OcrForm`] values and
//! runs the same [`mpdfu_ocr::execute_task`] the CLI uses on the shared
//! [`JobManager`]. Both frontends therefore produce equivalent searchable
//! PDFs for the same options. Every visible string comes from the English
//! bundle through [`TextId`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_ocr::{LangpackStore, OcrForm, ProgressObserver};
use mpdfu_runtime::{CommandOutcome, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedResult = Arc<Mutex<Option<mpdfu_runtime::Result<CommandOutcome>>>>;

/// Register every screen the OCR domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_ocr::SCREENS {
        registry.register(*spec, |spec| Box::new(OcrScreen::new(spec)));
    }
}

/// Worker-side observer bridging domain progress to a GUI job.
struct JobObserver {
    ctx: JobContext,
}

impl ProgressObserver for JobObserver {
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

/// How a finished worker reports its terminal state.
enum Terminal {
    Succeeded,
    Cancelled,
    Failed(String),
}

impl JobObserver {
    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

/// The OCR screen.
#[derive(Debug)]
pub struct OcrScreen {
    spec: ScreenSpec,
    form: OcrForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedResult>,
    outcome: Option<CommandOutcome>,
    error: Option<ErrorReport>,
    cancelled: bool,
    preview: String,
    packs: Vec<mpdfu_ocr::LangpackInfo>,
    status: String,
    pack_source: String,
    pack_code: String,
    batch_inputs: String,
}

impl OcrScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            form: OcrForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            outcome: None,
            error: None,
            cancelled: false,
            preview: String::new(),
            packs: Vec::new(),
            status: String::new(),
            pack_source: String::new(),
            pack_code: String::new(),
            batch_inputs: String::new(),
        }
    }

    /// The spec this screen was registered with.
    #[must_use]
    pub fn spec(&self) -> ScreenSpec {
        self.spec
    }

    /// The editable form (exposed for headless tests).
    #[must_use]
    pub fn form(&self) -> &OcrForm {
        &self.form
    }

    /// Mutable form access for tests and integration code.
    pub fn form_mut(&mut self) -> &mut OcrForm {
        &mut self.form
    }

    /// Whether a job is currently active.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    fn poll_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(crate::model::jobs::Job::status) else {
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
                    self.error = Some(ErrorReport::from_error(&err, t(TextId::OCR_TITLE)));
                }
            }
            None => {
                self.outcome = None;
                self.error = None;
            }
        }
    }

    fn start_run(&mut self) {
        let task = match self.form.build_task() {
            Ok(task) => task,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::OCR_TITLE)));
                self.outcome = None;
                self.cancelled = false;
                return;
            }
        };
        let context = self.form.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t_args(
            TextId::OCR_JOB_LABEL,
            &[("count", &task.options.pages.as_text())],
        );
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = mpdfu_ocr::execute_task(&task, &context, &mut observer);
            let terminal = match &result {
                Ok(_) => Terminal::Succeeded,
                Err(err) if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled => {
                    Terminal::Cancelled
                }
                Err(err) => Terminal::Failed(err.to_string()),
            };
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(result);
            }
            observer.finish(terminal);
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

    fn refresh_packs(&mut self) {
        let store = LangpackStore::new(None);
        match store.list() {
            Ok(packs) => {
                self.packs = packs;
                self.status.clear();
            }
            Err(err) => {
                self.status = err.to_string();
            }
        }
    }

    fn install_packs(&mut self) {
        let source = PathBuf::from(self.pack_source.trim());
        if source.as_os_str().is_empty() {
            t(TextId::OCR_PACK_DIR_HINT).clone_into(&mut self.status);
            return;
        }
        match LangpackStore::new(None).install(&source, &[]) {
            Ok(result) => {
                self.status = t_args(
                    TextId::OCR_PACK_LOADED,
                    &[
                        ("count", &result.installed.len().to_string()),
                        ("dir", &LangpackStore::new(None).dir().display().to_string()),
                    ],
                );
                self.refresh_packs();
            }
            Err(err) => self.status = err.to_string(),
        }
    }

    fn preview_pages(&mut self) {
        let input = PathBuf::from(self.form.input.trim());
        let count = if input
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "tif" | "tiff" | "bmp"
                )
            }) {
            1
        } else {
            match mpdfu_engine::PdfEngine::new().inspect_document(&input) {
                Ok(info) => info.page_count,
                Err(err) => {
                    self.status = err.to_string();
                    return;
                }
            }
        };
        let selection = if self.form.pages.trim().is_empty() {
            mpdfu_ocr::PageSelection::all()
        } else {
            match mpdfu_ocr::parse_page_range(&self.form.pages) {
                Ok(selection) => selection,
                Err(err) => {
                    self.status = err.to_string();
                    return;
                }
            }
        };
        let pages = selection.resolve(count);
        self.preview = if pages.is_empty() {
            t(TextId::OCR_PACK_EMPTY).to_owned()
        } else {
            t_args(
                TextId::OCR_PREVIEW_PAGES,
                &[(
                    "pages",
                    &pages
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                )],
            )
        };
    }

    fn render_input(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::OCR_TITLE));
        ui.label(t(TextId::OCR_SUBTITLE));
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_INPUT));
            ui.add(
                egui::TextEdit::singleline(&mut self.form.input)
                    .hint_text(t(TextId::OCR_INPUT_HINT))
                    .desired_width(320.0),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PASSWORD));
            ui.add(
                egui::TextEdit::singleline(&mut self.form.password)
                    .password(true)
                    .hint_text(t(TextId::OCR_PASSWORD_HINT)),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PAGES));
            ui.add(
                egui::TextEdit::singleline(&mut self.form.pages)
                    .desired_width(140.0)
                    .hint_text(t(TextId::OCR_PAGES_HINT)),
            );
            if ui.button(t(TextId::OCR_PREVIEW)).clicked() {
                self.preview_pages();
            }
        });
        ui.label(
            egui::RichText::new(t(TextId::OCR_PREVIEW_HINT))
                .small()
                .weak(),
        );
        if !self.preview.is_empty() {
            ui.label(&self.preview);
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_LANGUAGES));
            ui.add(
                egui::TextEdit::singleline(&mut self.form.languages)
                    .desired_width(160.0)
                    .hint_text(t(TextId::OCR_LANGUAGES_HINT)),
            );
            ui.label(t(TextId::OCR_DPI));
            ui.add(egui::DragValue::new(&mut self.form.dpi).range(72..=600));
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_ORIENTATION));
            ui.selectable_value(
                &mut self.form.orientation,
                mpdfu_ocr::OrientationMode::Auto,
                t(TextId::OCR_ORIENTATION_AUTO),
            );
            ui.selectable_value(
                &mut self.form.orientation,
                mpdfu_ocr::OrientationMode::On,
                t(TextId::OCR_ORIENTATION_ON),
            );
            ui.selectable_value(
                &mut self.form.orientation,
                mpdfu_ocr::OrientationMode::Off,
                t(TextId::OCR_ORIENTATION_OFF),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_HELPER));
            ui.add(
                egui::TextEdit::singleline(&mut self.form.helper)
                    .hint_text(t(TextId::OCR_HELPER_HINT)),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_TESSDATA));
            ui.add(
                egui::TextEdit::singleline(&mut self.form.tessdata)
                    .hint_text(t(TextId::OCR_TESSDATA_HINT)),
            );
        });
    }

    fn render_packs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::OCR_PACKS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PACK_DIR));
            ui.add(
                egui::TextEdit::singleline(&mut self.pack_source)
                    .hint_text(t(TextId::OCR_PACK_DIR_HINT))
                    .desired_width(260.0),
            );
            if ui.button(t(TextId::OCR_PACK_INSTALL)).clicked() {
                self.install_packs();
            }
            if ui.button(t(TextId::OCR_PACK_LIST)).clicked() {
                self.refresh_packs();
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PACK_CODE));
            ui.add(egui::TextEdit::singleline(&mut self.pack_code).desired_width(90.0));
            if ui.button(t(TextId::OCR_PACK_REMOVE)).clicked() {
                let code = self.pack_code.trim().to_owned();
                if !code.is_empty() {
                    match LangpackStore::new(None).remove(&[code]) {
                        Ok(_) => self.refresh_packs(),
                        Err(err) => self.status = err.to_string(),
                    }
                }
            }
        });
        if self.packs.is_empty() {
            ui.label(t(TextId::OCR_PACK_EMPTY));
        } else {
            ui.label(t(TextId::A11Y_OCR_PACK_LIST));
            for pack in &self.packs {
                ui.label(t_args(
                    TextId::OCR_PACK_ENTRY,
                    &[
                        ("code", &pack.code),
                        ("bytes", &pack.bytes.to_string()),
                        ("sha256", &pack.sha256),
                    ],
                ));
            }
        }
    }

    fn render_options(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_OUTPUT));
            ui.add(egui::TextEdit::singleline(&mut self.form.out).desired_width(260.0));
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_OUT_DIR));
            ui.add(egui::TextEdit::singleline(&mut self.form.out_dir).desired_width(260.0));
        });
        ui.checkbox(&mut self.form.overwrite, t(TextId::OCR_OVERWRITE));
        ui.checkbox(&mut self.form.dry_run, t(TextId::OCR_DRY_RUN));
        ui.label(t(TextId::OCR_BATCH_INPUTS));
        ui.add(
            egui::TextEdit::multiline(&mut self.batch_inputs)
                .desired_rows(3)
                .hint_text(t(TextId::OCR_BATCH_HINT)),
        );
    }

    fn render_result(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::OCR_RESULT));
        let job_status = self.job.and_then(|id| self.jobs.get(id)).map(|job| {
            (
                job.status(),
                job.progress(),
                job.message().unwrap_or_default().to_owned(),
            )
        });
        if let Some((status, progress, message)) = job_status {
            let fraction = progress.fraction().unwrap_or(0.0);
            ui.add(
                egui::ProgressBar::new(fraction)
                    .text(t(TextId::OCR_PROGRESS))
                    .desired_width(240.0),
            );
            ui.label(t(TextId::A11Y_OCR_PROGRESS));
            ui.label(message);
            if status.is_active() && ui.button(t(TextId::OCR_CANCEL)).clicked() {
                self.request_cancel();
            }
        } else if self.cancelled {
            ui.label(t(TextId::OCR_CANCELLED));
        } else if !self.status.is_empty() {
            ui.label(&self.status);
        } else if let Some(outcome) = &self.outcome {
            ui.label(t_args(TextId::OCR_DONE, &[("summary", &outcome.summary)]));
            ui.label(t(TextId::OCR_OUTPUTS));
            if outcome.outputs.is_empty() {
                ui.label(t(TextId::OCR_NO_OUTPUTS));
            } else {
                for path in &outcome.outputs {
                    ui.label(path.display().to_string());
                }
            }
            if self.form.dry_run {
                ui.label(t(TextId::OCR_PLAN_ONLY));
            }
            if !outcome.warnings.is_empty() {
                ui.label(t(TextId::OCR_WARNINGS));
                for warning in &outcome.warnings {
                    ui.label(warning);
                }
            }
        } else {
            ui.label(t(TextId::OCR_IDLE));
        }
        if let Some(error) = &self.error {
            ui.label(t(error.title));
            ui.label(&error.cause);
            ui.label(&error.next_action);
        }
    }

    fn render_help(ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::OCR_HELP_TITLE));
        ui.label(t(TextId::OCR_HELP_BODY));
        ui.label(t(TextId::OCR_HELP_LIMIT_NON_ENGLISH));
        ui.label(t(TextId::OCR_HELP_LIMIT_HANDWRITING));
        ui.label(t(TextId::OCR_HELP_LIMIT_ALIGNMENT));
        ui.label(t(TextId::OCR_HELP_LIMIT_SKEW));
        ui.label(t(TextId::OCR_HELP_LIMIT_OFFLINE));
        ui.label(t(TextId::OCR_HELP_BATCH));
    }
}

/// Accessible name of the batch input list (kept separate for headless tests).
impl OcrScreen {
    fn a11y_input_list(ui: &mut egui::Ui) {
        ui.label(t(TextId::A11Y_OCR_INPUT_LIST));
    }
}

impl ScreenView for OcrScreen {
    fn render(&mut self, ui: &mut egui::Ui, ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        let _ = ctx;
        self.render_input(ui);
        ui.separator();
        self.render_packs(ui);
        ui.separator();
        self.render_options(ui);
        Self::a11y_input_list(ui);
        if ui.button(t(TextId::OCR_RUN)).clicked() && !self.is_running() {
            if self.form.input.trim().is_empty() {
                t(TextId::OCR_NEED_INPUT).clone_into(&mut self.status);
            } else {
                self.start_run();
            }
        }
        self.render_result(ui);
        Self::render_help(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::OcrScreen;
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenRegistry};
    use eframe::egui;
    use mpdfu_runtime::ScreenSpec;

    #[test]
    fn ocr_screen_registers_and_renders_headlessly() {
        let mut registry = ScreenRegistry::new();
        super::register(&mut registry);
        let spec = ScreenSpec {
            id: "ocr",
            title: "OCR",
            about: "Recognize text in scanned pages",
        };
        let screen = registry.create(spec.id);
        assert!(screen.is_some());
        let context = egui::Context::default();
        let mut actions = Vec::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(mut screen) = registry.create(spec.id) {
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
    fn ocr_form_defaults_and_cli_args_are_stable() {
        let screen = OcrScreen::new(ScreenSpec {
            id: "ocr",
            title: "OCR",
            about: "About",
        });
        let form = screen.form();
        assert_eq!(form.languages, "eng");
        assert_eq!(form.dpi, 300);
        let args = form.cli_args();
        assert_eq!(args[0], "");
        assert!(args.contains(&"--orientation".to_owned()));
        assert!(t(TextId::OCR_TITLE).contains("OCR"));
    }
}
