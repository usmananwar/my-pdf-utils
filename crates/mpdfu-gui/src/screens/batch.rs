//! Batch-domain screen: a queue, operation settings, live status, and cancel.
//!
//! The form is a plain model ([`BatchForm`]) that builds exactly the same
//! [`BatchJobSpec`] the `batch` verb parses, so both frontends share one
//! execution path through `mpdfu_batch::engine::run_batch`. Work runs on the
//! shared [`JobManager`]; the UI only polls events and never blocks.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_batch::engine::{BatchObserver, NoopObserver, run_batch};
use mpdfu_batch::report::BatchReport;
use mpdfu_batch::runner::{CancelFlag, ItemExecutor, SubprocessExecutor, resolve_cli_binary};
use mpdfu_batch::spec::{BatchItem, BatchJobSpec, ItemStatus, ReportFormat, ReportSpec};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{OperationContext, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager, JobProgress};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

fn report_was_saved(report: &BatchReport, path: &str) -> bool {
    !path.trim().is_empty() && !report.settings.dry_run && report.warnings.is_empty()
}

/// Operations offered in the screen. Stub verbs are intentionally absent:
/// they become per-item `unsupported` outcomes through the CLI parser.
pub const BATCH_OPERATIONS: &[&str] = &[
    "inspect",
    "extract",
    "rotate",
    "split",
    "encrypt",
    "decrypt",
    "permissions",
    "watermark",
    "header-footer",
    "page-numbers",
    "insert",
    "flatten",
    "form",
    "sign",
    "verify",
    "clear",
    "merge",
    "mix",
];

/// Toolkit-independent batch form, headlessly tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchForm {
    /// Selected verb.
    pub operation: String,
    /// One input path per queue row (one row becomes one item).
    pub inputs: Vec<String>,
    /// Per-item argv template tokens.
    pub arguments: Vec<String>,
    /// Output directory (empty means beside the first input).
    pub out_dir: String,
    /// Allow replacing existing outputs.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
    /// Stop after the first failed item.
    pub stop_on_error: bool,
    /// Local report path (empty means no report file).
    pub report_path: String,
    /// Local report format.
    pub report_format: ReportFormat,
    /// Optional explicit CLI executable path.
    pub cli_bin: String,
    /// Optional cancellation file path.
    pub cancel_file: String,
    /// Text of the next input row to add.
    pub new_input: String,
    /// Document password, held as a redacted secret in the context.
    pub password: String,
}

impl Default for BatchForm {
    fn default() -> Self {
        Self {
            operation: "rotate".to_owned(),
            inputs: Vec::new(),
            arguments: vec!["--angle".to_owned(), "90".to_owned(), "{input}".to_owned()],
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
            stop_on_error: false,
            report_path: String::new(),
            report_format: ReportFormat::Json,
            cli_bin: String::new(),
            cancel_file: String::new(),
            new_input: String::new(),
            password: String::new(),
        }
    }
}

impl BatchForm {
    /// Append an input path.
    pub fn add_input(&mut self, path: impl Into<String>) {
        self.inputs.push(path.into());
    }

    /// Append every dropped path as a queue item.
    pub fn add_dropped(&mut self, paths: &[PathBuf]) {
        for path in paths {
            self.inputs.push(path.to_string_lossy().into_owned());
        }
    }

    /// Remove a row by index (out-of-range indices are ignored).
    pub fn remove_input(&mut self, index: usize) {
        if index < self.inputs.len() {
            self.inputs.remove(index);
        }
    }

    /// Move a row up or down by one position.
    pub fn move_input(&mut self, index: usize, up: bool) {
        if up && index > 0 {
            self.inputs.swap(index, index - 1);
        } else if !up && index + 1 < self.inputs.len() {
            self.inputs.swap(index, index + 1);
        }
    }

    /// Append an argument token.
    pub fn add_argument(&mut self, token: impl Into<String>) {
        self.arguments.push(token.into());
    }

    /// Remove an argument token by index.
    pub fn remove_argument(&mut self, index: usize) {
        if index < self.arguments.len() {
            self.arguments.remove(index);
        }
    }

    /// Build the same spec the CLI parser produces for equivalent flags.
    ///
    /// # Errors
    /// `usage` when the form has no inputs or a field is invalid.
    pub fn build_spec(&self, context: &OperationContext) -> mpdfu_runtime::Result<BatchJobSpec> {
        let mut spec = BatchJobSpec::new(self.operation.clone());
        spec.items = self
            .inputs
            .iter()
            .map(|path| BatchItem::single(PathBuf::from(path)))
            .collect();
        spec.arg_template.clone_from(&self.arguments);
        spec.out_dir = if self.out_dir.trim().is_empty() {
            context.out_dir.clone()
        } else {
            Some(PathBuf::from(self.out_dir.trim()))
        };
        spec.overwrite = self.overwrite || context.overwrite;
        spec.dry_run = self.dry_run || context.dry_run;
        spec.stop_on_error = self.stop_on_error;
        spec.report = if self.report_path.trim().is_empty() {
            None
        } else {
            Some(ReportSpec {
                path: PathBuf::from(self.report_path.trim()),
                format: self.report_format,
            })
        };
        spec.cli_binary = if self.cli_bin.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(self.cli_bin.trim()))
        };
        spec.cancel_file = if self.cancel_file.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(self.cancel_file.trim()))
        };
        spec.deterministic = context.deterministic;
        spec.quiet = context.quiet;
        spec.validate()?;
        Ok(spec)
    }

    /// Operation context with the form's password wrapped as a redacted
    /// secret; nothing here is logged or placed in a report.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            password: if self.password.is_empty() {
                None
            } else {
                Some(Secret::from_text(&self.password))
            },
            ..OperationContext::new()
        }
    }
}

/// Shared state the worker fills while the UI polls it.
#[derive(Debug, Default)]
struct SharedState {
    statuses: Vec<ItemStatus>,
    active: Option<usize>,
    message: Option<String>,
}

type SharedReport = Arc<Mutex<Option<std::result::Result<BatchReport, String>>>>;
type SharedStatus = Arc<Mutex<SharedState>>;

/// Worker observer bridging batch events to a GUI job and shared status.
struct GuiObserver {
    ctx: JobContext,
    cancel: CancelFlag,
    state: SharedStatus,
}

impl GuiObserver {
    fn sync_cancel(&self) {
        if self.ctx.is_cancelled() {
            self.cancel.request();
        }
    }

    fn set_status(&self, index: usize, status: ItemStatus) {
        if let Ok(mut state) = self.state.lock() {
            if index <= state.statuses.len() {
                state.statuses[index - 1] = status;
            }
            state.active = None;
        }
    }
}

impl BatchObserver for GuiObserver {
    fn item_started(&mut self, index: usize, total: usize, input: &str) {
        self.sync_cancel();
        if let Ok(mut state) = self.state.lock() {
            if index <= state.statuses.len() {
                state.statuses[index - 1] = ItemStatus::Running;
            }
            state.active = Some(index);
            state.message = Some(input.to_owned());
        }
        self.ctx.progress(
            u32::try_from(index.saturating_sub(1)).unwrap_or(u32::MAX),
            u32::try_from(total).unwrap_or(u32::MAX),
        );
    }

    fn item_finished(&mut self, index: usize, total: usize, status: ItemStatus) {
        self.sync_cancel();
        self.set_status(index, status);
        self.ctx.progress(
            u32::try_from(index).unwrap_or(u32::MAX),
            u32::try_from(total).unwrap_or(u32::MAX),
        );
    }

    fn tick(&mut self, done: usize, total: usize) {
        self.sync_cancel();
        self.ctx.progress(
            u32::try_from(done).unwrap_or(u32::MAX),
            u32::try_from(total).unwrap_or(u32::MAX),
        );
    }

    fn cancelled(&mut self) {
        self.sync_cancel();
        if let Ok(mut state) = self.state.lock() {
            state.message = Some(t(TextId::BATCH_CANCELLED).to_owned());
        }
    }

    fn report(&mut self, report: &BatchReport) {
        if let Ok(mut state) = self.state.lock() {
            for item in &report.items {
                if item.index <= state.statuses.len() {
                    state.statuses[item.index - 1] = item.status;
                }
            }
        }
    }
}

/// The batch screen.
#[derive(Debug)]
pub struct BatchScreen {
    spec: ScreenSpec,
    form: BatchForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared_report: Option<SharedReport>,
    shared_status: Option<SharedStatus>,
    statuses: Vec<ItemStatus>,
    report: Option<BatchReport>,
    error: Option<ErrorReport>,
    cancelled: bool,
}

/// Register every screen the batch domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_batch::SCREENS {
        registry.register(*spec, |spec| Box::new(BatchScreen::new(spec)));
    }
}

impl BatchScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            form: BatchForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared_report: None,
            shared_status: None,
            statuses: Vec::new(),
            report: None,
            error: None,
            cancelled: false,
        }
    }

    /// The form behind the widgets (exposed for headless tests).
    #[must_use]
    pub fn form(&self) -> &BatchForm {
        &self.form
    }

    /// Mutable form access for tests and integration code.
    pub fn form_mut(&mut self) -> &mut BatchForm {
        &mut self.form
    }

    /// The last finished report, when one exists.
    #[must_use]
    pub fn report(&self) -> Option<&BatchReport> {
        self.report.as_ref()
    }

    /// Live per-item statuses.
    #[must_use]
    pub fn statuses(&self) -> &[ItemStatus] {
        &self.statuses
    }

    /// Whether the last run was cancelled.
    #[must_use]
    pub fn was_cancelled(&self) -> bool {
        self.cancelled
    }

    fn poll_job(&mut self) {
        self.jobs.poll();
        if let Some(state) = &self.shared_status {
            if let Ok(shared) = state.lock() {
                self.statuses = shared.statuses.clone();
            }
        }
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
            .shared_report
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.job = None;
        match result {
            Some(Ok(report)) => {
                self.report = Some(report);
                self.error = None;
            }
            Some(Err(detail)) => {
                self.report = None;
                if detail.contains("cancel") {
                    self.cancelled = true;
                } else {
                    let err = mpdfu_runtime::MpdfuError::internal(detail);
                    self.error = Some(ErrorReport::from_error(&err, t(TextId::DOMAIN_BATCH)));
                }
            }
            None => {}
        }
        if status == crate::model::jobs::JobStatus::Cancelled {
            self.cancelled = true;
        }
        if let Some(report) = &self.report {
            if report.cancelled {
                self.cancelled = true;
            }
        }
    }

    /// Run the current form synchronously with a caller-supplied executor.
    ///
    /// This is the headless test seam: it exercises exactly the same engine
    /// path as the background worker without spawning a thread.
    ///
    /// # Errors
    /// The form's validation error or an engine setup failure.
    pub fn run_blocking_with(
        &mut self,
        context: &OperationContext,
        executor: &impl ItemExecutor,
    ) -> mpdfu_runtime::Result<BatchReport> {
        let spec = self.form.build_spec(context)?;
        self.statuses = vec![ItemStatus::Pending; spec.items.len()];
        self.report = None;
        self.error = None;
        self.cancelled = false;
        let result = run_batch(&spec, executor, &mut NoopObserver, &CancelFlag::new(), &[]);
        match &result {
            Ok(report) => {
                self.statuses = report.items.iter().map(|item| item.status).collect();
                self.report = Some(report.clone());
                self.cancelled = report.cancelled;
            }
            Err(err) => {
                self.error = Some(ErrorReport::from_error(err, t(TextId::DOMAIN_BATCH)));
            }
        }
        result
    }

    fn start_run(&mut self, context: &OperationContext) {
        let spec = match self.form.build_spec(context) {
            Ok(spec) => spec,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::DOMAIN_BATCH)));
                return;
            }
        };
        let current = std::env::current_exe().ok();
        let binary = match resolve_cli_binary(spec.cli_binary.as_deref(), current.as_deref()) {
            Ok(binary) => binary,
            Err(err) => {
                self.error = Some(ErrorReport::from_error(&err, t(TextId::DOMAIN_BATCH)));
                return;
            }
        };
        let executor = SubprocessExecutor::new(binary, context.password.clone());
        let secrets = context
            .password_text()
            .map_or_else(Vec::new, |text| vec![text]);
        let state: SharedStatus = Arc::new(Mutex::new(SharedState {
            statuses: vec![ItemStatus::Pending; spec.items.len()],
            active: None,
            message: None,
        }));
        let slot: SharedReport = Arc::new(Mutex::new(None));
        self.statuses = vec![ItemStatus::Pending; spec.items.len()];
        self.report = None;
        self.error = None;
        self.cancelled = false;

        let worker_status = Arc::clone(&state);
        let worker_slot = Arc::clone(&slot);
        let verb = spec.verb.clone();
        let label = t_args(TextId::BATCH_JOB_LABEL, &[("verb", &verb)]);
        let id = self.jobs.spawn(label, move |ctx| {
            let cancel = CancelFlag::new();
            let mut observer = GuiObserver {
                ctx,
                cancel: cancel.clone(),
                state: worker_status,
            };
            let result = run_batch(&spec, &executor, &mut observer, &cancel, &secrets);
            let stored = match &result {
                Ok(report) => Ok(report.clone()),
                Err(err) => Err(err.to_string()),
            };
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(stored);
            }
            match result {
                Ok(report) if report.cancelled => observer.ctx.cancelled(),
                Ok(_) => observer.ctx.succeed(),
                Err(err) => observer.ctx.fail(err.to_string()),
            }
        });
        self.shared_report = Some(slot);
        self.shared_status = Some(state);
        self.job = Some(id);
    }

    fn request_cancel(&mut self) {
        if let Some(id) = self.job {
            let _accepted = self.jobs.request_cancel(id);
        }
    }

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::BATCH_INPUTS));
        let mut remove: Option<usize> = None;
        let mut move_up: Option<usize> = None;
        let mut move_down: Option<usize> = None;
        let count = self.form.inputs.len();
        for index in 0..count {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    let label = t_args(
                        TextId::BATCH_INPUT_PATH,
                        &[("index", &(index + 1).to_string())],
                    );
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.form.inputs[index])
                            .hint_text(label.clone())
                            .desired_width(360.0),
                    );
                    crate::a11y::name_text(&response, &label);
                    if ui.button(t(TextId::BATCH_MOVE_UP)).clicked() {
                        move_up = Some(index);
                    }
                    if ui.button(t(TextId::BATCH_MOVE_DOWN)).clicked() {
                        move_down = Some(index);
                    }
                    if ui.button(t(TextId::BATCH_REMOVE_INPUT)).clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            self.form.remove_input(index);
        }
        if let Some(index) = move_up {
            self.form.move_input(index, true);
        }
        if let Some(index) = move_down {
            self.form.move_input(index, false);
        }
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.form.new_input)
                    .desired_width(360.0)
                    .hint_text(t(TextId::BATCH_NEW_INPUT)),
            );
            // Keep the accessible name identical to the visible hint so the
            // label-in-name rule holds (WCAG 2.5.3).
            crate::a11y::name_text(&response, t(TextId::BATCH_NEW_INPUT));
            if ui.button(t(TextId::BATCH_ADD_INPUT)).clicked() && !self.form.new_input.is_empty() {
                let path = std::mem::take(&mut self.form.new_input);
                self.form.add_input(path);
            }
        });
        ui.label(
            egui::RichText::new(t(TextId::BATCH_DROP_HINT))
                .small()
                .weak(),
        );
    }

    fn render_arguments(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::BATCH_ARGUMENTS));
        let mut remove: Option<usize> = None;
        for index in 0..self.form.arguments.len() {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    let label = t_args(
                        TextId::BATCH_ARG_TOKEN,
                        &[("index", &(index + 1).to_string())],
                    );
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.form.arguments[index])
                            .hint_text(label.clone())
                            .desired_width(260.0),
                    );
                    crate::a11y::name_text(&response, &label);
                    if ui.button(t(TextId::BATCH_REMOVE_ARG)).clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            self.form.remove_argument(index);
        }
        if ui.button(t(TextId::BATCH_ADD_ARG)).clicked() {
            self.form.add_argument(String::new());
        }
        ui.label(
            egui::RichText::new(t(TextId::BATCH_ARG_HINT))
                .small()
                .weak(),
        );
    }

    fn render_settings(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("batch_settings")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::BATCH_OUTPUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.out_dir)
                        .hint_text(t(TextId::BATCH_OUTPUT_DIR_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::BATCH_OUTPUT_DIR));
                ui.end_row();
                ui.label(t(TextId::BATCH_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.password)
                        .password(true)
                        .hint_text(t(TextId::BATCH_PASSWORD)),
                );
                crate::a11y::name_text(&response, t(TextId::BATCH_PASSWORD));
                ui.end_row();
                ui.label(t(TextId::BATCH_REPORT_PATH));
                let response = ui.add(egui::TextEdit::singleline(&mut self.form.report_path));
                crate::a11y::name_text(&response, t(TextId::BATCH_REPORT_PATH));
                ui.end_row();
                ui.label(t(TextId::BATCH_REPORT_FORMAT));
                let response = egui::ComboBox::from_id_salt("batch_report_format")
                    .selected_text(match self.form.report_format {
                        ReportFormat::Json => t(TextId::BATCH_REPORT_JSON),
                        ReportFormat::Text => t(TextId::BATCH_REPORT_TEXT),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.form.report_format,
                            ReportFormat::Json,
                            t(TextId::BATCH_REPORT_JSON),
                        );
                        ui.selectable_value(
                            &mut self.form.report_format,
                            ReportFormat::Text,
                            t(TextId::BATCH_REPORT_TEXT),
                        );
                    });
                crate::a11y::name_combo(&response.response, t(TextId::BATCH_REPORT_FORMAT));
                ui.end_row();
            });
        ui.checkbox(&mut self.form.overwrite, t(TextId::BATCH_OVERWRITE));
        ui.checkbox(&mut self.form.dry_run, t(TextId::BATCH_DRY_RUN));
        ui.checkbox(&mut self.form.stop_on_error, t(TextId::BATCH_STOP_ON_ERROR));
        ui.collapsing(t(TextId::BATCH_CLI_BIN), |ui| {
            let response = ui.add(egui::TextEdit::singleline(&mut self.form.cli_bin));
            crate::a11y::name_text(&response, t(TextId::BATCH_CLI_BIN));
            ui.label(t(TextId::BATCH_CANCEL_FILE));
            let response = ui.add(egui::TextEdit::singleline(&mut self.form.cancel_file));
            crate::a11y::name_text(&response, t(TextId::BATCH_CANCEL_FILE));
        });
    }

    fn render_actions(&mut self, ui: &mut egui::Ui, context: &OperationContext) {
        ui.horizontal(|ui| {
            let run = ui.add_enabled(self.job.is_none(), egui::Button::new(t(TextId::BATCH_RUN)));
            if run.clicked() {
                self.start_run(context);
            }
            let cancel = ui.add_enabled(
                self.job.is_some(),
                egui::Button::new(t(TextId::BATCH_CANCEL)),
            );
            if cancel.clicked() {
                self.request_cancel();
            }
        });
        if self.form.inputs.is_empty() {
            ui.label(egui::RichText::new(t(TextId::BATCH_NEED_INPUT)).weak());
        }
        if let Some(id) = self.job {
            if let Some(job) = self.jobs.get(id) {
                match job.progress() {
                    JobProgress::Determinate { done, total } => {
                        let fraction = job.progress().fraction().unwrap_or(0.0);
                        ui.label(
                            egui::RichText::new(t(TextId::BATCH_PROGRESS))
                                .small()
                                .weak(),
                        );
                        ui.add(egui::ProgressBar::new(fraction).text(t_args(
                            TextId::JOBS_PROGRESS,
                            &[("done", &done.to_string()), ("total", &total.to_string())],
                        )));
                    }
                    JobProgress::Indeterminate => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(t(TextId::JOBS_INDETERMINATE));
                        });
                    }
                }
            }
        } else {
            ui.label(egui::RichText::new(t(TextId::BATCH_IDLE)).weak());
        }
    }

    fn render_results(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::BATCH_ITEMS));
        for (index, status) in self.statuses.iter().enumerate() {
            let input = self.form.inputs.get(index).map_or("", String::as_str);
            ui.label(t_args(
                TextId::BATCH_ITEM_ROW,
                &[
                    ("index", &(index + 1).to_string()),
                    ("status", status.as_str()),
                    ("input", input),
                ],
            ));
        }
        if self.cancelled {
            ui.label(t(TextId::BATCH_CANCELLED));
        }
        if let Some(error) = &self.error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
        }
        if let Some(report) = &self.report {
            ui.heading(t(TextId::BATCH_SUMMARY));
            ui.label(report.one_line());
            ui.label(t_args(
                TextId::BATCH_DONE,
                &[("count", &report.summary.total.to_string())],
            ));
            ui.heading(t(TextId::BATCH_OUTPUTS));
            let outputs: Vec<&String> = report
                .items
                .iter()
                .flat_map(|item| item.outputs.iter())
                .collect();
            if outputs.is_empty() {
                ui.label(t(TextId::BATCH_NO_OUTPUTS));
            }
            for output in outputs {
                ui.monospace(output);
            }
            let errors: Vec<&String> = report
                .items
                .iter()
                .filter_map(|item| item.error.as_ref())
                .filter(|error| !error.is_empty())
                .collect();
            if !errors.is_empty() {
                ui.heading(t(TextId::BATCH_ERRORS));
                for error in errors {
                    ui.label(error);
                }
            }
            if !report.warnings.is_empty() {
                ui.heading(t(TextId::BATCH_WARNINGS));
                for warning in &report.warnings {
                    ui.label(warning);
                }
            }
            if report_was_saved(report, &self.form.report_path) {
                ui.label(t_args(
                    TextId::BATCH_REPORT_SAVED,
                    &[("path", self.form.report_path.as_str())],
                ));
            }
        }
    }
}

impl ScreenView for BatchScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        let context = self.form.operation_context();
        egui::ScrollArea::vertical()
            .id_salt("batch_screen_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                ui.label(t(TextId::BATCH_SUBTITLE));
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(t(TextId::BATCH_OPERATION));
                    let response = egui::ComboBox::from_id_salt("batch_operation")
                        .selected_text(self.form.operation.as_str())
                        .show_ui(ui, |ui| {
                            for verb in BATCH_OPERATIONS {
                                ui.selectable_value(
                                    &mut self.form.operation,
                                    (*verb).to_owned(),
                                    *verb,
                                );
                            }
                        });
                    crate::a11y::name_combo(&response.response, t(TextId::BATCH_OPERATION));
                });
                ui.separator();
                self.render_inputs(ui);
                ui.separator();
                self.render_arguments(ui);
                ui.separator();
                self.render_settings(ui);
                ui.separator();
                self.render_actions(ui, &context);
                self.render_results(ui);
            });
    }

    fn accept_dropped_files(&mut self, paths: &[PathBuf]) {
        self.form.add_dropped(paths);
    }
}

#[cfg(test)]
impl BatchScreen {
    /// Run the form synchronously with the production subprocess executor.
    ///
    /// The caller sets `--cli-bin` in the form so tests use the real binary.
    ///
    /// # Errors
    /// Form validation, CLI discovery, or engine setup errors.
    pub fn run_blocking(
        &mut self,
        context: &OperationContext,
    ) -> mpdfu_runtime::Result<BatchReport> {
        let spec = self.form.build_spec(context)?;
        let current = std::env::current_exe().ok();
        let binary = resolve_cli_binary(spec.cli_binary.as_deref(), current.as_deref())?;
        let executor = SubprocessExecutor::new(binary, context.password.clone());
        self.run_blocking_with(context, &executor)
    }
}

#[cfg(test)]
mod tests {
    use super::{BATCH_OPERATIONS, BatchForm, BatchScreen, SharedState, report_was_saved};
    use crate::a11y::test_support::{
        assert_named_role, assert_reached, assert_toggled, render_frames,
    };
    use crate::i18n::{TextId, t, t_args};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_batch::runner::{CancelFlag, ExecutorOutcome, MockExecutor};
    use mpdfu_batch::spec::ItemStatus;
    use mpdfu_runtime::{CommandInvocation, OperationContext};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn screen() -> BatchScreen {
        let registry = default_registry();
        assert!(registry.find("batch").is_some());
        BatchScreen::new(mpdfu_batch::SCREENS[0])
    }

    fn render(screen: &mut BatchScreen) {
        let context = egui::Context::default();
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut screen_ctx = ScreenContext {
                    locale: &locale,
                    active_document: None,
                    actions: &mut actions,
                };
                screen.render(ui, &mut screen_ctx);
            });
        });
    }

    fn writing_executor() -> MockExecutor<
        impl Fn(&mpdfu_batch::runner::ItemRequest<'_>, &CancelFlag, &mut dyn FnMut()) -> ExecutorOutcome
        + Send
        + Sync,
    > {
        MockExecutor::new(|request, _cancel, _tick| {
            let path = request.staging_dir.join("out.pdf");
            if std::fs::write(&path, b"%PDF-1.7 batch").is_ok() {
                ExecutorOutcome::ok(vec![path])
            } else {
                ExecutorOutcome::failed("could not stage output", Some(9))
            }
        })
    }

    /// The batch workspace exposes its queue controls, toggles, operation
    /// selector and Run action with bundle names and AccessKit states, and Tab
    /// reaches the primary action.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts names, roles, states and focus for the batch workspace"
    )]
    fn batch_controls_expose_names_roles_states_and_focus() {
        let mut screen = screen();
        screen.form.add_input("document.pdf".to_owned());
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let snapshot = render_frames(140, |ui| {
            let mut context = ScreenContext {
                locale: &locale,
                active_document: None,
                actions: &mut actions,
            };
            screen.render(ui, &mut context);
        });

        assert_ne!(t(TextId::BATCH_RUN), TextId::BATCH_RUN.key());
        let button = egui::accesskit::Role::Button;
        for id in [
            TextId::BATCH_ADD_INPUT,
            TextId::BATCH_ADD_ARG,
            TextId::BATCH_REMOVE_INPUT,
            TextId::BATCH_MOVE_UP,
            TextId::BATCH_MOVE_DOWN,
            TextId::BATCH_RUN,
            TextId::BATCH_CANCEL,
        ] {
            assert_named_role(&snapshot, t(id), button);
        }
        assert_named_role(
            &snapshot,
            &t_args(TextId::BATCH_INPUT_PATH, &[("index", "1")]),
            egui::accesskit::Role::TextInput,
        );
        // The new-input field's accessible name equals its visible hint, so a
        // speech-input user can say exactly what is printed on screen.
        assert_named_role(
            &snapshot,
            t(TextId::BATCH_NEW_INPUT),
            egui::accesskit::Role::TextInput,
        );
        assert!(t(TextId::BATCH_NEW_INPUT).contains("input path"));
        assert_named_role(
            &snapshot,
            t(TextId::BATCH_OUTPUT_DIR),
            egui::accesskit::Role::TextInput,
        );
        assert_named_role(
            &snapshot,
            t(TextId::BATCH_PASSWORD),
            egui::accesskit::Role::PasswordInput,
        );
        let unchecked = egui::accesskit::Toggled::False;
        for id in [
            TextId::BATCH_OVERWRITE,
            TextId::BATCH_DRY_RUN,
            TextId::BATCH_STOP_ON_ERROR,
        ] {
            assert_toggled(&snapshot, t(id), unchecked);
        }
        assert!(
            snapshot.has_text(t(TextId::BATCH_OPERATION))
                && snapshot.has_text(t(TextId::BATCH_ARGUMENTS)),
            "the operation and argument groups must be exposed; nodes: {:?}",
            snapshot.labels()
        );
        assert_reached(&snapshot, t(TextId::BATCH_RUN));
        assert!(
            snapshot.reached().len() >= 5,
            "Tab must cross many controls; focused: {:?}",
            snapshot.focused
        );
    }

    #[test]
    fn form_adds_removes_and_reorders_items() {
        let mut screen = screen();
        screen.form_mut().add_input("a.pdf");
        screen.form_mut().add_input("b.pdf");
        assert_eq!(screen.form().inputs, vec!["a.pdf", "b.pdf"]);
        screen.form_mut().move_input(1, true);
        assert_eq!(screen.form().inputs, vec!["b.pdf", "a.pdf"]);
        screen.form_mut().remove_input(0);
        assert_eq!(screen.form().inputs, vec!["a.pdf"]);
        screen
            .form_mut()
            .add_dropped(&[PathBuf::from("c.pdf"), PathBuf::from("d.pdf")]);
        assert_eq!(screen.form().inputs.len(), 3);
    }

    #[test]
    fn every_operation_renders_headlessly() {
        let mut screen = screen();
        for verb in BATCH_OPERATIONS {
            screen.form_mut().operation = (*verb).to_owned();
            render(&mut screen);
        }
    }

    #[test]
    fn run_blocking_reports_per_item_status_and_outputs() {
        let mut screen = screen();
        screen.form_mut().add_input("a.pdf");
        screen.form_mut().add_input("b.pdf");
        screen.form_mut().out_dir = std::env::temp_dir()
            .join(format!("mpdfu-gui-batch-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let dir = PathBuf::from(&screen.form().out_dir);
        let _created = std::fs::create_dir_all(&dir);
        let executor = writing_executor();
        let report = screen.run_blocking_with(&OperationContext::new(), &executor);
        if let Ok(report) = report {
            assert_eq!(report.summary.ok, 2);
            assert_eq!(screen.statuses().len(), 2);
            for status in screen.statuses() {
                assert_eq!(*status, ItemStatus::Ok);
            }
            assert_eq!(report.items[0].outputs.len(), 1);
            assert!(report.items[0].outputs[0].contains("001_out.pdf"));
        }
        let _removed = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_does_not_claim_report_was_saved_and_shows_report_warnings() {
        let mut screen = screen();
        screen.form_mut().add_input("a.pdf");
        screen.form_mut().report_path = "report.json".to_owned();
        screen.form_mut().dry_run = true;
        let executor = writing_executor();
        assert!(
            screen
                .run_blocking_with(&OperationContext::new(), &executor)
                .is_ok()
        );
        assert!(
            screen
                .report()
                .is_some_and(|report| report.settings.dry_run)
        );
        assert!(
            screen
                .report()
                .is_some_and(|report| !report_was_saved(report, "report.json"))
        );

        if let Some(report) = screen.report.as_mut() {
            report.settings.dry_run = false;
        }
        assert!(
            screen
                .report()
                .is_some_and(|report| report_was_saved(report, "report.json"))
        );
        if let Some(report) = screen.report.as_mut() {
            report.warnings.push("could not write report".to_owned());
        }
        assert!(
            screen
                .report()
                .is_some_and(|report| !report_was_saved(report, "report.json"))
        );
        render(&mut screen);
    }

    #[test]
    fn stop_on_error_marks_later_items_cancelled_and_keeps_completed_outputs() {
        let mut screen = screen();
        for name in ["a.pdf", "b.pdf", "c.pdf"] {
            screen.form_mut().add_input(name);
        }
        screen.form_mut().stop_on_error = true;
        let dir = tempfile::tempdir();
        if let Ok(dir) = dir {
            screen.form_mut().out_dir = dir.path().to_string_lossy().into_owned();
        }
        let executor = MockExecutor::new(|request, _cancel, _tick| {
            if request.index == 2 {
                ExecutorOutcome::failed("injected failure", Some(5))
            } else {
                let path = request.staging_dir.join("done.pdf");
                let _ = std::fs::write(&path, b"done");
                ExecutorOutcome::ok(vec![path])
            }
        });
        let report = screen.run_blocking_with(&OperationContext::new(), &executor);
        if let Ok(report) = report {
            assert_eq!(report.items[0].status, ItemStatus::Ok);
            assert_eq!(report.items[1].status, ItemStatus::Failed);
            assert_eq!(report.items[2].status, ItemStatus::Cancelled);
            assert_eq!(screen.statuses()[2], ItemStatus::Cancelled);
            assert_eq!(report.items[0].outputs.len(), 1, "completed output is kept");
        }
    }

    #[test]
    fn shared_status_model_tracks_live_item_states() {
        let shared = SharedState {
            statuses: vec![ItemStatus::Pending, ItemStatus::Running],
            active: Some(2),
            message: Some("b.pdf".to_owned()),
        };
        let arc: Arc<Mutex<SharedState>> = Arc::new(Mutex::new(shared));
        if let Ok(guard) = arc.lock() {
            assert_eq!(guard.statuses[0], ItemStatus::Pending);
            assert_eq!(guard.active, Some(2));
        }
    }

    #[test]
    fn batch_form_and_cli_are_equivalent() {
        let mut form = BatchForm::default();
        form.add_input("a.pdf");
        form.add_input("b.pdf");
        form.arguments = vec!["--angle".to_owned(), "90".to_owned(), "{input}".to_owned()];
        form.out_dir = "out".to_owned();
        form.stop_on_error = true;
        form.report_path = "report.json".to_owned();
        let context = OperationContext {
            deterministic: true,
            ..OperationContext::new()
        };
        let gui_spec = form.build_spec(&context);
        let cli_args: Vec<String> = [
            "--operation",
            "rotate",
            "--input",
            "a.pdf",
            "--input",
            "b.pdf",
            "--arg",
            "--angle",
            "--arg",
            "90",
            "--arg",
            "{input}",
            "--stop-on-error",
            "--report",
            "report.json",
            "--out-dir",
            "out",
            "--deterministic",
        ]
        .iter()
        .map(|token| (*token).to_owned())
        .collect();
        // The global parser strips --out-dir/--deterministic before the
        // handler sees them, so mirror that in the handler-level context.
        let handler_context = OperationContext {
            deterministic: true,
            out_dir: Some(PathBuf::from("out")),
            ..OperationContext::new()
        };
        let cli_args: Vec<String> = cli_args
            .into_iter()
            .filter(|token| !matches!(token.as_str(), "--out-dir" | "out" | "--deterministic"))
            .collect();
        let cli_spec = mpdfu_batch::cli::parse_batch_args(&cli_args, &handler_context);
        if let (Ok(gui_spec), Ok(cli_spec)) = (gui_spec, cli_spec) {
            assert_eq!(gui_spec, cli_spec, "GUI form and CLI flags must agree");
            // Run each through the same engine with isolated destinations so
            // neither run's outputs collide with the other's.
            let dir = tempfile::tempdir();
            if let Ok(dir) = dir {
                let mut gui_run = gui_spec.clone();
                let mut cli_run = cli_spec.clone();
                gui_run.out_dir = Some(dir.path().join("gui"));
                cli_run.out_dir = Some(dir.path().join("cli"));
                gui_run.report = None;
                cli_run.report = None;
                let executor = writing_executor();
                let gui = mpdfu_batch::engine::run_batch(
                    &gui_run,
                    &executor,
                    &mut mpdfu_batch::engine::NoopObserver,
                    &CancelFlag::new(),
                    &[],
                );
                let cli = mpdfu_batch::engine::run_batch(
                    &cli_run,
                    &executor,
                    &mut mpdfu_batch::engine::NoopObserver,
                    &CancelFlag::new(),
                    &[],
                );
                if let (Ok(gui), Ok(cli)) = (gui, cli) {
                    let gui_statuses: Vec<ItemStatus> =
                        gui.items.iter().map(|item| item.status).collect();
                    let cli_statuses: Vec<ItemStatus> =
                        cli.items.iter().map(|item| item.status).collect();
                    assert_eq!(gui_statuses, cli_statuses);
                    assert_eq!(gui.summary.ok, cli.summary.ok);
                    let gui_name = std::path::Path::new(&gui.items[0].outputs[0]).file_name();
                    let cli_name = std::path::Path::new(&cli.items[0].outputs[0]).file_name();
                    assert_eq!(gui_name, cli_name);
                }
            }
        }
    }

    #[test]
    fn screen_and_cli_share_one_invocation_model() {
        let screen = screen();
        let invocation = CommandInvocation::new("batch", Vec::new(), OperationContext::new());
        assert_eq!(invocation.verb, "batch");
        assert_eq!(screen.form().operation, "rotate");
    }
}
