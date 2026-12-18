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
use mpdfu_runtime::error::ErrorCategory;
use mpdfu_runtime::{CommandOutcome, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedResult = Arc<Mutex<Option<mpdfu_runtime::Result<CommandOutcome>>>>;

/// A single-line text field whose accessible name (and optional hint) come
/// from the English bundle, mirroring the annotate screen's fields.
fn named_text_field(ui: &mut egui::Ui, value: &mut String, name: &str, hint: &str, width: f32) {
    let response = ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(width)
            .hint_text(hint),
    );
    let text = value.clone();
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
        info.current_text_value = Some(text.clone());
        info
    });
}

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

    /// Inputs for the next run: every non-comment line of the batch list
    /// when it has entries, otherwise the single input field.
    fn run_inputs(&self) -> Vec<String> {
        let listed: Vec<String> = self
            .batch_inputs
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_owned)
            .collect();
        if !listed.is_empty() {
            return listed;
        }
        let single = self.form.input.trim().to_owned();
        if single.is_empty() {
            Vec::new()
        } else {
            vec![single]
        }
    }

    fn start_run(&mut self) {
        let inputs = self.run_inputs();
        if inputs.is_empty() {
            t(TextId::OCR_NEED_INPUT).clone_into(&mut self.status);
            self.outcome = None;
            self.error = None;
            self.cancelled = false;
            return;
        }
        let mut tasks = Vec::with_capacity(inputs.len());
        for input in &inputs {
            let mut form = self.form.clone();
            form.input.clone_from(input);
            match form.build_task() {
                Ok(task) => tasks.push(task),
                Err(err) => {
                    self.error = Some(ErrorReport::from_error(&err, t(TextId::OCR_TITLE)));
                    self.outcome = None;
                    self.cancelled = false;
                    return;
                }
            }
        }
        let context = self.form.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = if tasks.len() == 1 {
            t_args(
                TextId::OCR_JOB_LABEL,
                &[("count", &tasks[0].options.pages.as_text())],
            )
        } else {
            t_args(
                TextId::OCR_JOB_LABEL_FILES,
                &[("count", &tasks.len().to_string())],
            )
        };
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = mpdfu_ocr::execute_task_list(&tasks, &context, &mut observer);
            let terminal = match &result {
                Ok(_) if observer.is_cancelled() => Terminal::Cancelled,
                Ok(_) => Terminal::Succeeded,
                Err(err) if err.category() == ErrorCategory::Cancelled => Terminal::Cancelled,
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

    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "the input panel keeps every field and its accessible name in one visible place"
    )]
    fn render_input(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::OCR_TITLE));
        ui.label(t(TextId::OCR_SUBTITLE));
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_INPUT));
            named_text_field(
                ui,
                &mut self.form.input,
                t(TextId::OCR_INPUT),
                t(TextId::OCR_INPUT_HINT),
                320.0,
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PASSWORD));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.form.password)
                    .password(true)
                    .hint_text(t(TextId::OCR_PASSWORD_HINT)),
            );
            let value = self.form.password.clone();
            response.widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit,
                    true,
                    t(TextId::OCR_PASSWORD),
                );
                info.current_text_value = Some(value.clone());
                info
            });
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PAGES));
            named_text_field(
                ui,
                &mut self.form.pages,
                t(TextId::OCR_PAGES),
                t(TextId::OCR_PAGES_HINT),
                140.0,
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
            named_text_field(
                ui,
                &mut self.form.languages,
                t(TextId::OCR_LANGUAGES),
                t(TextId::OCR_LANGUAGES_HINT),
                160.0,
            );
            ui.label(t(TextId::OCR_DPI));
            let response = ui.add(egui::DragValue::new(&mut self.form.dpi).range(72..=600));
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, t(TextId::OCR_DPI))
            });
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
            named_text_field(
                ui,
                &mut self.form.helper,
                t(TextId::OCR_HELPER),
                t(TextId::OCR_HELPER_HINT),
                f32::INFINITY,
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_TESSDATA));
            named_text_field(
                ui,
                &mut self.form.tessdata,
                t(TextId::OCR_TESSDATA),
                t(TextId::OCR_TESSDATA_HINT),
                f32::INFINITY,
            );
        });
    }

    fn render_packs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::OCR_PACKS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_PACK_DIR));
            named_text_field(
                ui,
                &mut self.pack_source,
                t(TextId::OCR_PACK_DIR),
                t(TextId::OCR_PACK_DIR_HINT),
                260.0,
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
            named_text_field(ui, &mut self.pack_code, t(TextId::OCR_PACK_CODE), "", 90.0);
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
            named_text_field(ui, &mut self.form.out, t(TextId::OCR_OUTPUT), "", 260.0);
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::OCR_OUT_DIR));
            named_text_field(
                ui,
                &mut self.form.out_dir,
                t(TextId::OCR_OUT_DIR),
                "",
                260.0,
            );
        });
        ui.checkbox(&mut self.form.overwrite, t(TextId::OCR_OVERWRITE));
        ui.checkbox(&mut self.form.dry_run, t(TextId::OCR_DRY_RUN));
        ui.label(t(TextId::OCR_BATCH_INPUTS));
        let response = ui.add(
            egui::TextEdit::multiline(&mut self.batch_inputs)
                .desired_rows(3)
                .hint_text(t(TextId::OCR_BATCH_HINT)),
        );
        let text = self.batch_inputs.clone();
        response.widget_info(|| {
            let mut info = egui::WidgetInfo::labeled(
                egui::WidgetType::TextEdit,
                true,
                t(TextId::A11Y_OCR_INPUT_LIST),
            );
            info.current_text_value = Some(text.clone());
            info
        });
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
            self.start_run();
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
    use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};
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

    /// The batch input list is not decoration: every listed file goes
    /// through the same job (planned here, in dry-run mode), one output
    /// each.
    #[test]
    fn batch_input_list_runs_every_listed_file()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let mut listed = Vec::new();
        for name in ["first.pdf", "second.pdf", "third.pdf"] {
            let path = temp.path().join(name);
            std::fs::write(&path, b"%PDF-fixture")?;
            listed.push(path.to_string_lossy().into_owned());
        }
        let mut screen = OcrScreen::new(ScreenSpec {
            id: "ocr",
            title: "OCR",
            about: "About",
        });
        screen.form.dry_run = true;
        screen.batch_inputs = listed.join("\n");
        assert_eq!(screen.run_inputs(), listed, "one input per non-empty line");

        screen.start_run();
        assert!(screen.is_running(), "the batch job must start");
        wait_for_terminal(&mut screen, std::time::Duration::from_secs(10))?;
        assert!(screen.error.is_none(), "a dry-run batch must not fail");
        let outcome = screen.outcome.as_ref().ok_or("no batch outcome")?;
        assert_eq!(
            outcome.outputs.len(),
            3,
            "one planned output per listed file: {:?}",
            outcome.outputs
        );
        assert!(
            outcome.summary.contains("3 of 3 file(s)"),
            "{}",
            outcome.summary
        );
        for output in &outcome.outputs {
            assert!(
                output.extension().is_some_and(|ext| ext == "pdf"),
                "OCR outputs are PDFs: {output:?}"
            );
        }

        // The single-input path still works when the list is empty.
        screen.batch_inputs.clear();
        screen.form.input = listed[0].clone();
        screen.form.dry_run = true;
        screen.start_run();
        wait_for_terminal(&mut screen, std::time::Duration::from_secs(10))?;
        let outcome = screen.outcome.as_ref().ok_or("no single outcome")?;
        assert_eq!(outcome.outputs.len(), 1, "{:?}", outcome.outputs);
        Ok(())
    }

    /// Empty validation: with neither an input nor a list, Run reports the
    /// bundle message instead of starting a job.
    #[test]
    fn run_without_any_input_reports_the_bundle_message() {
        let mut screen = OcrScreen::new(ScreenSpec {
            id: "ocr",
            title: "OCR",
            about: "About",
        });
        screen.start_run();
        assert!(!screen.is_running());
        assert_eq!(screen.status, t(TextId::OCR_NEED_INPUT));
    }

    /// Headless keyboard/AccessKit pass: the key OCR controls expose their
    /// bundle names with the right roles and Tab focus reaches them.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts accessible names, roles, and focus traversal"
    )]
    fn ocr_controls_are_keyboard_reachable_and_named() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut screen = OcrScreen::new(ScreenSpec {
            id: "ocr",
            title: "OCR",
            about: "About",
        });
        let mut actions = Vec::new();
        let mut focused_names: Vec<String> = Vec::new();
        let mut nodes = Vec::new();
        for step in 0..60 {
            let mut events = Vec::new();
            if step > 0 {
                events.push(egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 1800.0),
                )),
                events,
                ..Default::default()
            };
            let output = context.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut screen_ctx = ScreenContext {
                        locale: &crate::locale::Locale::from_tag("en-US"),
                        active_document: None,
                        actions: &mut actions,
                    };
                    screen.render(ui, &mut screen_ctx);
                });
            });
            if let Some(update) = output.platform_output.accesskit_update {
                if let Some((_, focused)) = update.nodes.iter().find(|(id, _)| *id == update.focus)
                {
                    if let Some(name) = focused.label() {
                        focused_names.push(name.to_owned());
                    }
                }
                nodes = update.nodes;
            }
        }
        let names: Vec<&str> = nodes.iter().filter_map(|(_, node)| node.label()).collect();
        let role_of = |name: &str| {
            nodes
                .iter()
                .find(|(_, node)| node.label() == Some(name))
                .map(|(_, node)| node.role())
        };
        for (label, role) in [
            (t(TextId::OCR_INPUT), egui::accesskit::Role::TextInput),
            (t(TextId::OCR_PAGES), egui::accesskit::Role::TextInput),
            (t(TextId::OCR_LANGUAGES), egui::accesskit::Role::TextInput),
            (t(TextId::OCR_HELPER), egui::accesskit::Role::TextInput),
            (t(TextId::OCR_TESSDATA), egui::accesskit::Role::TextInput),
            (t(TextId::OCR_DPI), egui::accesskit::Role::SpinButton),
            (
                t(TextId::A11Y_OCR_INPUT_LIST),
                egui::accesskit::Role::TextInput,
            ),
            (t(TextId::OCR_RUN), egui::accesskit::Role::Button),
            (t(TextId::OCR_OVERWRITE), egui::accesskit::Role::CheckBox),
            (t(TextId::OCR_DRY_RUN), egui::accesskit::Role::CheckBox),
            // egui exposes selectable labels as buttons.
            (
                t(TextId::OCR_ORIENTATION_AUTO),
                egui::accesskit::Role::Button,
            ),
        ] {
            assert_eq!(
                role_of(label),
                Some(role),
                "control '{label}' must be exposed as {role:?}; nodes: {names:?}"
            );
        }
        let reached: std::collections::BTreeSet<&str> =
            focused_names.iter().map(String::as_str).collect();
        for label in [
            t(TextId::OCR_INPUT),
            t(TextId::OCR_LANGUAGES),
            t(TextId::OCR_DPI),
            t(TextId::OCR_RUN),
        ] {
            assert!(
                reached.contains(label),
                "Tab must reach '{label}'; focused: {focused_names:?}"
            );
        }
    }

    /// Poll the screen's job until it reaches a terminal state.
    fn wait_for_terminal(
        screen: &mut OcrScreen,
        budget: std::time::Duration,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let start = std::time::Instant::now();
        while screen.is_running() && start.elapsed() < budget {
            screen.poll_job();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if screen.is_running() {
            return Err("the OCR job did not finish in time".into());
        }
        Ok(())
    }
}
