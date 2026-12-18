//! Forms-domain screen: inspect, fill, edit, flatten, and exchange
//! interactive form data.
//!
//! The screen renders a form over [`FormsForm`], turns it into a
//! [`mpdfu_forms::FormTask`], and runs the task on the shared
//! [`JobManager`] so document work never blocks the UI thread. The work
//! itself lives in `mpdfu-forms`/`mpdfu-engine` and is shared with the CLI,
//! so equivalent options give equivalent documents. Every user-visible
//! string is a [`TextId`].

use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_engine::{AcroFieldKind, AcroFormReport, FieldAlignment};
use mpdfu_forms::controller::{FormsForm, TabTraversal};
#[cfg(test)]
use mpdfu_forms::model::NoopObserver;
use mpdfu_forms::model::{
    DataFormat, FormProgressObserver, FormTask, ImportReport, MismatchPolicy,
};
use mpdfu_runtime::{CommandOutcome, MpdfuError, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager, JobProgress};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedResult = Arc<Mutex<Option<mpdfu_runtime::Result<CommandOutcome>>>>;

/// Register every screen the forms domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_forms::SCREENS {
        registry.register(*spec, |spec| Box::new(FormsScreen::new(spec)));
    }
}

/// One runnable action of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormAction {
    Inspect,
    Fill,
    Export,
    Import,
    Reset,
    Flatten,
    Create,
    Edit,
    Delete,
    TabOrder,
}

impl FormAction {
    fn label(self) -> TextId {
        match self {
            Self::Inspect => TextId::FORMS_INSPECT,
            Self::Fill => TextId::FORMS_FILL,
            Self::Export => TextId::FORMS_EXPORT,
            Self::Import => TextId::FORMS_IMPORT,
            Self::Reset => TextId::FORMS_RESET,
            Self::Flatten => TextId::FORMS_FLATTEN,
            Self::Create => TextId::FORMS_CREATE,
            Self::Edit => TextId::FORMS_EDIT_APPLY,
            Self::Delete => TextId::FORMS_DELETE,
            Self::TabOrder => TextId::FORMS_TAB_APPLY,
        }
    }
}

/// Worker-side observer bridging domain progress to a GUI job.
struct JobObserver {
    ctx: JobContext,
}

impl FormProgressObserver for JobObserver {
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

fn kind_label(kind: AcroFieldKind) -> &'static str {
    match kind {
        AcroFieldKind::Text => t(TextId::FORMS_TYPE_TEXT),
        AcroFieldKind::CheckBox => t(TextId::FORMS_TYPE_CHECKBOX),
        AcroFieldKind::RadioGroup => t(TextId::FORMS_TYPE_RADIO),
        AcroFieldKind::ComboBox => t(TextId::FORMS_TYPE_COMBO),
        AcroFieldKind::ListBox => t(TextId::FORMS_TYPE_LIST),
        AcroFieldKind::PushButton => t(TextId::FORMS_TYPE_PUSHBUTTON),
        AcroFieldKind::Signature => t(TextId::FORMS_TYPE_SIGNATURE),
        AcroFieldKind::Unknown => t(TextId::COMMON_NONE),
    }
}

fn format_label(format: DataFormat) -> &'static str {
    match format {
        DataFormat::Fdf => t(TextId::FORMS_FORMAT_FDF),
        DataFormat::Xfdf => t(TextId::FORMS_FORMAT_XFDF),
        DataFormat::Json => t(TextId::FORMS_FORMAT_JSON),
        DataFormat::Csv => t(TextId::FORMS_FORMAT_CSV),
    }
}

fn alignment_label(alignment: FieldAlignment) -> &'static str {
    match alignment {
        FieldAlignment::Left => t(TextId::FORMS_ALIGN_LEFT),
        FieldAlignment::Center => t(TextId::FORMS_ALIGN_CENTER),
        FieldAlignment::Right => t(TextId::FORMS_ALIGN_RIGHT),
    }
}

/// The forms screen.
#[derive(Debug)]
pub struct FormsScreen {
    spec: ScreenSpec,
    form: FormsForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedResult>,
    outcome: Option<CommandOutcome>,
    error: Option<ErrorReport>,
    cancelled: bool,
    tab_order: Vec<String>,
    tab_traversal: TabTraversal,
    tab_selected: usize,
    flatten_confirmed: bool,
}

impl FormsScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            form: FormsForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            outcome: None,
            error: None,
            cancelled: false,
            tab_order: Vec::new(),
            tab_traversal: TabTraversal::default(),
            tab_selected: 0,
            flatten_confirmed: false,
        }
    }

    /// The form behind the widgets (exposed for headless tests).
    #[must_use]
    pub fn form(&self) -> &FormsForm {
        &self.form
    }

    /// Mutable form access for tests and integration code.
    pub fn form_mut(&mut self) -> &mut FormsForm {
        &mut self.form
    }

    /// Logical Tab order currently shown by the screen.
    #[must_use]
    pub fn tab_order(&self) -> &[String] {
        &self.tab_order
    }

    /// Logical Tab/Shift+Tab traversal state.
    #[must_use]
    pub fn tab_traversal(&self) -> &TabTraversal {
        &self.tab_traversal
    }

    fn build_task(&self, action: FormAction) -> mpdfu_runtime::Result<FormTask> {
        match action {
            FormAction::Inspect => self.form.build_inspect_task(),
            FormAction::Fill => self.form.build_fill_task(),
            FormAction::Export => self.form.build_export_task(),
            FormAction::Import => self.form.build_import_task(),
            FormAction::Reset => self.form.build_reset_task(),
            FormAction::Flatten => {
                if !self.flatten_confirmed {
                    return Err(MpdfuError::usage(
                        "flattening removes the interactive form; confirm it first",
                    ));
                }
                self.form.build_flatten_task()
            }
            FormAction::Create => self.form.build_create_task(),
            FormAction::Edit => self.form.build_edit_task(),
            FormAction::Delete => self.form.build_delete_task(),
            FormAction::TabOrder => self.form.build_tab_order_task(self.tab_order.clone()),
        }
    }

    fn apply_outcome(&mut self, outcome: CommandOutcome) {
        let report = outcome
            .data
            .as_ref()
            .and_then(|data| serde_json::from_value::<AcroFormReport>(data.clone()).ok());
        if let Some(report) = report {
            let path = outcome.inputs.first().cloned().unwrap_or_default();
            self.form.load_report(path, report);
            self.tab_order = self
                .form
                .report
                .as_ref()
                .map(|report| report.document_tab_order.clone())
                .unwrap_or_default();
            self.tab_traversal = TabTraversal::new(self.tab_order.clone());
            self.tab_selected = 0;
        }
        self.outcome = Some(outcome);
        self.error = None;
        self.cancelled = false;
    }

    fn apply_error(&mut self, err: &MpdfuError) {
        if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled {
            self.cancelled = true;
            self.error = None;
        } else {
            self.cancelled = false;
            self.error = Some(ErrorReport::from_error(err, t(TextId::FORMS_TITLE)));
        }
        self.outcome = None;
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
            Some(Ok(outcome)) => self.apply_outcome(outcome),
            Some(Err(err)) => self.apply_error(&err),
            None => {
                self.outcome = None;
                self.error = None;
            }
        }
    }

    fn start_job(&mut self, action: FormAction) {
        let task = match self.build_task(action) {
            Ok(task) => task,
            Err(err) => {
                self.apply_error(&err);
                return;
            }
        };
        let context = self.form.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t_args(TextId::FORMS_JOB_LABEL, &[("action", t(action.label()))]);
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = mpdfu_forms::execute_task(&task, &context, &mut observer);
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

    fn reload_tab_scope(&mut self) {
        let report = self.form.report.clone();
        self.tab_order = match (self.form.tab_page, report) {
            (Some(page), Some(report)) => report
                .page_tab_orders
                .iter()
                .find(|entry| entry.page_number == page)
                .map(|entry| entry.field_names.clone())
                .unwrap_or_default(),
            (None, Some(report)) => report.document_tab_order.clone(),
            _ => Vec::new(),
        };
        self.tab_traversal = TabTraversal::new(self.tab_order.clone());
        self.tab_selected = 0;
    }

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::FORMS_INPUT));
        egui::Grid::new("forms_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::FORMS_INPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.input)
                        .hint_text(t(TextId::FORMS_INPUT_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::FORMS_INPUT));
                ui.end_row();

                ui.label(t(TextId::FORMS_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.password)
                        .password(true)
                        .hint_text(t(TextId::FORMS_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::FORMS_PASSWORD));
                ui.end_row();

                ui.label(t(TextId::FORMS_OUT_PATH));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.output)
                        .hint_text(t(TextId::FORMS_OUT_PATH_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::FORMS_OUT_PATH));
                ui.end_row();

                ui.label(t(TextId::FORMS_OUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.out_dir)
                        .hint_text(t(TextId::FORMS_OUT_DIR_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::FORMS_OUT_DIR));
                ui.end_row();
            });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.form.overwrite, t(TextId::FORMS_OVERWRITE));
            ui.checkbox(&mut self.form.dry_run, t(TextId::FORMS_DRY_RUN));
        });
    }

    fn render_progress(&mut self, ui: &mut egui::Ui) {
        let progress = self.job.and_then(|id| self.jobs.get(id));
        match progress {
            Some(job) => match job.progress() {
                JobProgress::Determinate { done, total } => {
                    let fraction = job.progress().fraction().unwrap_or(0.0);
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
            },
            None => {
                ui.label(egui::RichText::new(t(TextId::FORMS_IDLE)).weak());
            }
        }
    }

    fn render_actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let running = self.job.is_some();
            if ui
                .add_enabled(!running, egui::Button::new(t(TextId::FORMS_INSPECT)))
                .clicked()
            {
                self.start_job(FormAction::Inspect);
            }
            if ui
                .add_enabled(running, egui::Button::new(t(TextId::FORMS_CANCEL)))
                .clicked()
            {
                self.request_cancel();
            }
        });
        self.render_progress(ui);
    }

    fn render_fields(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::FORMS_FIELDS));
        let Some(report) = self.form.report.clone() else {
            ui.label(egui::RichText::new(t(TextId::FORMS_NO_REPORT)).weak());
            return;
        };
        ui.label(t_args(
            TextId::FORMS_FIELDS_COUNT,
            &[("count", &report.fields.len().to_string())],
        ));
        if report.xfa.present {
            ui.label(egui::RichText::new(t(TextId::FORMS_XFA_PRESENT)).strong());
        }
        if report.push_buttons > 0 {
            ui.label(t(TextId::FORMS_PUSH_BUTTON_NOTE));
        }
        if report.signature_fields > 0 {
            ui.label(t(TextId::FORMS_SIGNATURE_NOTE));
        }
        let mut clicked: Option<usize> = None;
        egui::ScrollArea::vertical()
            .id_salt("forms_field_list")
            .max_height(220.0)
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(t(TextId::A11Y_FORMS_FIELD_LIST))
                        .small()
                        .weak(),
                );
                for (index, field) in report.fields.iter().enumerate() {
                    let page = field
                        .page_numbers
                        .first()
                        .map_or_else(|| "-".to_owned(), ToString::to_string);
                    let value = field.value.as_deref().unwrap_or(t(TextId::FORMS_NO_VALUE));
                    let tab = field
                        .tab_index
                        .map_or_else(|| "-".to_owned(), |tab| tab.to_string());
                    let row = t_args(
                        TextId::FORMS_FIELD_ROW,
                        &[
                            ("name", &field.name),
                            ("kind", kind_label(field.kind)),
                            ("page", &page),
                            ("value", value),
                            ("tab", &tab),
                        ],
                    );
                    if ui
                        .selectable_label(self.form.selected_field == index, row)
                        .clicked()
                    {
                        clicked = Some(index);
                    }
                }
            });
        if let Some(index) = clicked {
            self.form.select_field(index);
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one grid row per editable field property"
    )]
    fn render_editor(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::FORMS_EDIT));
        egui::Grid::new("forms_editor")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::FORMS_FIELD_NAME));
                let response = ui.add(egui::TextEdit::singleline(&mut self.form.field_name));
                crate::a11y::name_text(&response, t(TextId::FORMS_FIELD_NAME));
                ui.end_row();

                ui.label(t(TextId::FORMS_FIELD_VALUE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.field_value).desired_width(260.0),
                );
                crate::a11y::name_text(&response, t(TextId::FORMS_FIELD_VALUE));
                ui.end_row();

                ui.label(t(TextId::FORMS_FIELD_TYPE));
                let response = egui::ComboBox::from_id_salt("forms_field_type")
                    .selected_text(kind_label(self.form.field_kind))
                    .show_ui(ui, |ui| {
                        for kind in [
                            AcroFieldKind::Text,
                            AcroFieldKind::CheckBox,
                            AcroFieldKind::RadioGroup,
                            AcroFieldKind::ComboBox,
                            AcroFieldKind::ListBox,
                            AcroFieldKind::PushButton,
                            AcroFieldKind::Signature,
                        ] {
                            ui.selectable_value(&mut self.form.field_kind, kind, kind_label(kind));
                        }
                    });
                crate::a11y::name_combo(&response.response, t(TextId::FORMS_FIELD_TYPE));
                ui.end_row();

                ui.label(t(TextId::FORMS_FIELD_PAGE));
                let response = ui.add(egui::DragValue::new(&mut self.form.page).range(1..=100_000));
                crate::a11y::name_spin(&response, t(TextId::FORMS_FIELD_PAGE));
                ui.end_row();

                ui.label(t(TextId::FORMS_RECT));
                ui.horizontal(|ui| {
                    for (label, index) in [
                        (TextId::FORMS_RECT_X, 0),
                        (TextId::FORMS_RECT_Y, 1),
                        (TextId::FORMS_RECT_W, 2),
                        (TextId::FORMS_RECT_H, 3),
                    ] {
                        ui.label(t(label));
                        let response = ui.add(
                            egui::DragValue::new(&mut self.form.rect[index])
                                .speed(1.0)
                                .range(-100_000.0..=100_000.0),
                        );
                        crate::a11y::name_spin(&response, t(label));
                    }
                });
                ui.end_row();

                ui.label(t(TextId::FORMS_TOOLTIP));
                let response = ui.add(egui::TextEdit::singleline(&mut self.form.tooltip));
                crate::a11y::name_text(&response, t(TextId::FORMS_TOOLTIP));
                ui.end_row();

                ui.label(t(TextId::FORMS_DEFAULT));
                let response = ui.add(egui::TextEdit::singleline(&mut self.form.default_value));
                crate::a11y::name_text(&response, t(TextId::FORMS_DEFAULT));
                ui.end_row();

                ui.label(t(TextId::FORMS_OPTIONS));
                let response = ui.add(egui::TextEdit::singleline(&mut self.form.options));
                crate::a11y::name_text(&response, t(TextId::FORMS_OPTIONS));
                ui.end_row();

                ui.label(t(TextId::FORMS_FONT_SIZE));
                let response =
                    ui.add(egui::DragValue::new(&mut self.form.font_size).range(0.0..=1000.0));
                crate::a11y::name_spin(&response, t(TextId::FORMS_FONT_SIZE));
                ui.end_row();

                ui.label(t(TextId::FORMS_COLOR));
                ui.horizontal(|ui| {
                    for (index, label) in [
                        TextId::FORMS_COLOR_R,
                        TextId::FORMS_COLOR_G,
                        TextId::FORMS_COLOR_B,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let component = &mut self.form.color[index];
                        let response =
                            ui.add(egui::DragValue::new(component).speed(0.05).range(0.0..=1.0));
                        crate::a11y::name_spin(&response, t(label));
                    }
                });
                ui.end_row();

                ui.label(t(TextId::FORMS_ALIGN));
                let response = egui::ComboBox::from_id_salt("forms_alignment")
                    .selected_text(alignment_label(self.form.alignment))
                    .show_ui(ui, |ui| {
                        for alignment in [
                            FieldAlignment::Left,
                            FieldAlignment::Center,
                            FieldAlignment::Right,
                        ] {
                            ui.selectable_value(
                                &mut self.form.alignment,
                                alignment,
                                alignment_label(alignment),
                            );
                        }
                    });
                crate::a11y::name_combo(&response.response, t(TextId::FORMS_ALIGN));
                ui.end_row();

                ui.label(t(TextId::FORMS_ACTION));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.action)
                        .hint_text("uri:https://… or page:2"),
                );
                crate::a11y::name_text(&response, t(TextId::FORMS_ACTION));
                ui.end_row();

                ui.label(t(TextId::FORMS_CAPTION));
                let response = ui.add(egui::TextEdit::singleline(&mut self.form.caption));
                crate::a11y::name_text(&response, t(TextId::FORMS_CAPTION));
                ui.end_row();
            });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.form.required, t(TextId::FORMS_REQUIRED));
            ui.checkbox(&mut self.form.read_only, t(TextId::FORMS_READ_ONLY));
            ui.checkbox(&mut self.form.multiline, t(TextId::FORMS_MULTILINE));
            ui.checkbox(&mut self.form.multi_select, t(TextId::FORMS_MULTI_SELECT));
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::FORMS_CREATE)).clicked() {
                self.start_job(FormAction::Create);
            }
            if ui.button(t(TextId::FORMS_EDIT_APPLY)).clicked() {
                self.start_job(FormAction::Edit);
            }
            if ui.button(t(TextId::FORMS_FILL)).clicked() {
                self.start_job(FormAction::Fill);
            }
            if ui.button(t(TextId::FORMS_DELETE)).clicked() {
                self.start_job(FormAction::Delete);
            }
        });
    }

    fn render_data(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::FORMS_DATA));
        egui::Grid::new("forms_data").num_columns(2).show(ui, |ui| {
            ui.label(t(TextId::FORMS_DATA_PATH));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.form.data_path)
                    .hint_text(t(TextId::FORMS_DATA_PATH_HINT))
                    .desired_width(320.0),
            );
            crate::a11y::name_text(&response, t(TextId::FORMS_DATA_PATH));
            ui.end_row();

            ui.label(t(TextId::FORMS_DATA_FORMAT));
            let response = egui::ComboBox::from_id_salt("forms_data_format")
                .selected_text(format_label(self.form.data_format))
                .show_ui(ui, |ui| {
                    for format in DataFormat::ALL {
                        ui.selectable_value(
                            &mut self.form.data_format,
                            format,
                            format_label(format),
                        );
                    }
                });
            crate::a11y::name_combo(&response.response, t(TextId::FORMS_DATA_FORMAT));
            ui.end_row();

            ui.label(t(TextId::FORMS_MISMATCH));
            let response = egui::ComboBox::from_id_salt("forms_mismatch")
                .selected_text(match self.form.mismatch {
                    MismatchPolicy::Skip => t(TextId::FORMS_MISMATCH_SKIP),
                    MismatchPolicy::Fail => t(TextId::FORMS_MISMATCH_FAIL),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.form.mismatch,
                        MismatchPolicy::Skip,
                        t(TextId::FORMS_MISMATCH_SKIP),
                    );
                    ui.selectable_value(
                        &mut self.form.mismatch,
                        MismatchPolicy::Fail,
                        t(TextId::FORMS_MISMATCH_FAIL),
                    );
                });
            crate::a11y::name_combo(&response.response, t(TextId::FORMS_MISMATCH));
            ui.end_row();
        });
        ui.horizontal(|ui| {
            if ui.button(t(TextId::FORMS_EXPORT)).clicked() {
                self.start_job(FormAction::Export);
            }
            if ui.button(t(TextId::FORMS_IMPORT)).clicked() {
                self.start_job(FormAction::Import);
            }
        });
    }

    fn render_tab_order(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::FORMS_TAB_ORDER_SECTION));
        let pages: Vec<u32> = self
            .form
            .report
            .as_ref()
            .map(|report| {
                report
                    .page_tab_orders
                    .iter()
                    .map(|page| page.page_number)
                    .collect()
            })
            .unwrap_or_default();
        let previous_scope = self.form.tab_page;
        let response = egui::ComboBox::from_id_salt("forms_tab_scope")
            .selected_text(match self.form.tab_page {
                None => t(TextId::FORMS_TAB_PAGE_ALL).to_owned(),
                Some(page) => t_args(TextId::FORMS_PAGE_OPTION, &[("page", &page.to_string())]),
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.form.tab_page, None, t(TextId::FORMS_TAB_PAGE_ALL));
                for page in pages {
                    ui.selectable_value(
                        &mut self.form.tab_page,
                        Some(page),
                        t_args(TextId::FORMS_PAGE_OPTION, &[("page", &page.to_string())]),
                    );
                }
            });
        crate::a11y::name_combo(&response.response, t(TextId::FORMS_TAB_ORDER_SECTION));
        if previous_scope != self.form.tab_page {
            self.reload_tab_scope();
        }
        let mut move_up: Option<usize> = None;
        let mut move_down: Option<usize> = None;
        let mut clicked: Option<usize> = None;
        egui::ScrollArea::vertical()
            .id_salt("forms_tab_list")
            .max_height(180.0)
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(t(TextId::A11Y_FORMS_TAB_LIST))
                        .small()
                        .weak(),
                );
                for (index, name) in self.tab_order.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let entry = t_args(
                            TextId::FORMS_TAB_ENTRY,
                            &[("index", &index.to_string()), ("name", name)],
                        );
                        if ui
                            .selectable_label(self.tab_selected == index, entry)
                            .clicked()
                        {
                            clicked = Some(index);
                        }
                        if ui.button(t(TextId::FORMS_TAB_MOVE_UP)).clicked() {
                            move_up = Some(index);
                        }
                        if ui.button(t(TextId::FORMS_TAB_MOVE_DOWN)).clicked() {
                            move_down = Some(index);
                        }
                    });
                }
            });
        if let Some(index) = clicked {
            self.tab_selected = index;
            if let Some(name) = self.tab_order.get(index).cloned() {
                let _selected = self.tab_traversal.select(&name);
            }
        }
        if let Some(index) = move_up {
            if index > 0 {
                self.tab_order.swap(index, index - 1);
                self.tab_selected = index - 1;
            }
        }
        if let Some(index) = move_down {
            if index + 1 < self.tab_order.len() {
                self.tab_order.swap(index, index + 1);
                self.tab_selected = index + 1;
            }
        }
        ui.horizontal(|ui| {
            if ui.button(t(TextId::FORMS_TAB_APPLY)).clicked() {
                self.start_job(FormAction::TabOrder);
            }
            if ui.button(t(TextId::FORMS_TAB_PREVIOUS)).clicked() {
                let _previous = self.tab_traversal.previous_tab();
            }
            if ui.button(t(TextId::FORMS_TAB_NEXT)).clicked() {
                let _next = self.tab_traversal.next_tab();
            }
            if let Some(current) = self.tab_traversal.current() {
                let text = t_args(TextId::FORMS_TAB_CURRENT, &[("name", current)]);
                ui.label(text);
            }
        });
    }

    fn render_reset_flatten(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.form.reset_subset, t(TextId::FORMS_RESET_SUBSET));
            if ui.button(t(TextId::FORMS_RESET)).clicked() {
                self.start_job(FormAction::Reset);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut self.form.annotations,
                t(TextId::FORMS_FLATTEN_ANNOTATIONS),
            );
            ui.checkbox(
                &mut self.flatten_confirmed,
                t(TextId::FORMS_FLATTEN_CONFIRM),
            );
            if ui
                .add_enabled(
                    self.flatten_confirmed,
                    egui::Button::new(t(TextId::FORMS_FLATTEN)),
                )
                .clicked()
            {
                self.start_job(FormAction::Flatten);
            }
        });
        if !self.flatten_confirmed {
            ui.label(egui::RichText::new(t(TextId::FORMS_CONFIRM_HINT)).weak());
        }
    }

    fn render_result(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::FORMS_RESULT));
        if self.cancelled {
            ui.label(t(TextId::FORMS_CANCELLED));
        }
        if let Some(error) = &self.error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
            ui.collapsing(t(TextId::ERROR_DETAILS), |ui| {
                ui.code(&error.technical);
            });
        }
        if let Some(outcome) = self.outcome.clone() {
            ui.label(&outcome.summary);
            let heading = if self.form.dry_run {
                TextId::FORMS_PLAN_ONLY
            } else {
                TextId::FORMS_OUTPUTS
            };
            ui.label(egui::RichText::new(t(heading)).strong());
            if outcome.outputs.is_empty() {
                ui.label(t(TextId::FORMS_NO_OUTPUTS));
            }
            for output in &outcome.outputs {
                ui.monospace(output.display().to_string());
            }
            if let Some(report) = mismatch_report(&outcome) {
                ui.collapsing(t(TextId::FORMS_MISMATCH_REPORT), |ui| {
                    ui.label(t_args(
                        TextId::FORMS_APPLIED,
                        &[("count", &report.applied.len().to_string())],
                    ));
                    for (label, names) in [
                        (
                            TextId::FORMS_MISSING_IN_DOCUMENT,
                            &report.missing_in_document,
                        ),
                        (TextId::FORMS_MISSING_IN_DATA, &report.missing_in_data),
                    ] {
                        ui.label(egui::RichText::new(t(label)).strong());
                        if names.is_empty() {
                            ui.label(t(TextId::COMMON_NONE));
                        } else {
                            ui.monospace(names.join(", "));
                        }
                    }
                });
            }
            if !outcome.warnings.is_empty() {
                ui.collapsing(t(TextId::FORMS_WARNINGS), |ui| {
                    for warning in &outcome.warnings {
                        ui.label(warning);
                    }
                });
            }
        }
    }
}

/// Import mismatch report embedded in a form outcome, when present.
fn mismatch_report(outcome: &CommandOutcome) -> Option<ImportReport> {
    let data = outcome.data.as_ref()?;
    let mismatch = data.get("mismatch")?.clone();
    serde_json::from_value(mismatch).ok()
}

impl ScreenView for FormsScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        egui::ScrollArea::vertical()
            .id_salt("forms_screen_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                ui.label(t(TextId::FORMS_SUBTITLE));
                ui.separator();
                self.render_inputs(ui);
                self.render_actions(ui);
                self.render_fields(ui);
                self.render_editor(ui);
                self.render_data(ui);
                self.render_tab_order(ui);
                self.render_reset_flatten(ui);
                self.render_result(ui);
            });
    }
}

#[cfg(test)]
impl FormsScreen {
    /// Run one action synchronously, as the headless tests do.
    fn run_blocking(&mut self, action: FormAction) -> mpdfu_runtime::Result<CommandOutcome> {
        let task = self.build_task(action)?;
        let mut observer = NoopObserver;
        let result = self.form.run(&task, &mut observer);
        match &result {
            Ok(outcome) => self.apply_outcome(outcome.clone()),
            Err(err) => self.apply_error(err),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{FormAction, FormsScreen, kind_label};
    use crate::a11y::test_support::{
        assert_named_role, assert_reached, assert_toggled, render_frames,
    };
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_engine::{AcroFieldKind, Document, NewAcroField, PageBox};
    use mpdfu_runtime::key_store::Secret;
    use mpdfu_runtime::{CommandInvocation, OperationContext};

    /// Minimal one-page PDF.
    fn raw_pdf() -> Vec<u8> {
        let content = "BT /F1 12 Tf 50 700 Td (page) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> >>".to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
        ];
        let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// Build a form fixture with every field type; returns its path.
    fn form_fixture(
        dir: &std::path::Path,
    ) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let input = dir.join("forms.pdf");
        std::fs::write(&input, raw_pdf())?;
        let mut document = Document::open(&input, None)?;
        let rect = PageBox {
            x1: 50.0,
            y1: 640.0,
            x2: 250.0,
            y2: 664.0,
        };
        for (name, kind) in [
            ("text", AcroFieldKind::Text),
            ("check", AcroFieldKind::CheckBox),
            ("radio", AcroFieldKind::RadioGroup),
            ("combo", AcroFieldKind::ComboBox),
            ("list", AcroFieldKind::ListBox),
            ("push", AcroFieldKind::PushButton),
            ("sig", AcroFieldKind::Signature),
        ] {
            document.create_form_field(&NewAcroField::new(name, kind).on_page(1).at(rect))?;
        }
        let output = dir.join("forms-fields.pdf");
        document.save_as(&output, &mpdfu_runtime::atomic_io::WriteOptions::new())?;
        Ok(output)
    }

    fn screen() -> FormsScreen {
        let registry = default_registry();
        assert!(registry.find("forms").is_some());
        FormsScreen::new(mpdfu_forms::SCREENS[0])
    }

    fn render(screen: &mut FormsScreen) {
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

    #[test]
    fn default_screen_renders_without_a_report() {
        let mut screen = screen();
        render(&mut screen);
        assert!(screen.form().report.is_none());
    }

    /// The forms workspace exposes its action buttons, toggles and field-list
    /// name to AccessKit, and Tab reaches the export action. The destructive
    /// Flatten button carries its explicit confirmation toggle.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts names, roles, states and focus for the forms workspace"
    )]
    fn forms_controls_expose_names_roles_states_and_focus() {
        let mut screen = screen();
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

        assert_ne!(t(TextId::FORMS_EXPORT), TextId::FORMS_EXPORT.key());
        let button = egui::accesskit::Role::Button;
        for id in [
            TextId::FORMS_EXPORT,
            TextId::FORMS_IMPORT,
            TextId::FORMS_RESET,
            TextId::FORMS_FLATTEN,
        ] {
            assert_named_role(&snapshot, t(id), button);
        }
        let unchecked = egui::accesskit::Toggled::False;
        for id in [
            TextId::FORMS_OVERWRITE,
            TextId::FORMS_DRY_RUN,
            TextId::FORMS_RESET_SUBSET,
            TextId::FORMS_FLATTEN_ANNOTATIONS,
            TextId::FORMS_FLATTEN_CONFIRM,
        ] {
            assert_toggled(&snapshot, t(id), unchecked);
        }
        assert!(
            snapshot.has_text(t(TextId::FORMS_SUBTITLE)),
            "the workspace subtitle must be exposed; nodes: {:?}",
            snapshot.labels()
        );
        assert_reached(&snapshot, t(TextId::FORMS_EXPORT));
        assert!(
            snapshot.reached().len() >= 5,
            "Tab must cross many controls; focused: {:?}",
            snapshot.focused
        );
        // Primary fields carry programmatic names, not just values/placeholders.
        for id in [
            TextId::FORMS_INPUT,
            TextId::FORMS_OUT_PATH,
            TextId::FORMS_OUT_DIR,
        ] {
            assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
        }
        assert_named_role(
            &snapshot,
            t(TextId::FORMS_PASSWORD),
            egui::accesskit::Role::PasswordInput,
        );
    }

    #[test]
    fn inspected_report_renders_every_field_and_state() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = form_fixture(dir.path())?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        screen.run_blocking(FormAction::Inspect)?;
        let report = screen.form().report.clone().ok_or("report missing")?;
        assert_eq!(report.fields.len(), 7);
        render(&mut screen);
        // Selecting every field row renders each editor state.
        for index in 0..report.fields.len() {
            screen.form_mut().select_field(index);
            render(&mut screen);
        }
        assert!(screen.tab_order().len() >= 7);
        Ok(())
    }

    #[test]
    fn fill_outcome_and_mismatch_report_render() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = form_fixture(dir.path())?;
        let input_arg = input.display().to_string();
        let mut screen = screen();
        screen.form_mut().input = input_arg.clone();
        screen.run_blocking(FormAction::Inspect)?;
        screen.form_mut().field_name = "text".to_owned();
        screen.form_mut().field_value = "Filled".to_owned();
        let outcome = screen.run_blocking(FormAction::Fill)?;
        assert_eq!(
            outcome.data.as_ref().and_then(|d| d["subcommand"].as_str()),
            Some("fill")
        );
        render(&mut screen);

        let data_path = dir.path().join("fields.json");
        screen.form_mut().data_path = data_path.display().to_string();
        screen.run_blocking(FormAction::Export)?;
        let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&data_path)?)?;
        if let Some(fields) = data["fields"].as_array_mut() {
            fields.push(serde_json::json!({"name": "ghost", "values": ["x"]}));
        }
        std::fs::write(&data_path, serde_json::to_vec_pretty(&data)?)?;
        screen.form_mut().output = dir.path().join("imported.pdf").display().to_string();
        screen.run_blocking(FormAction::Import)?;
        render(&mut screen);
        Ok(())
    }

    #[test]
    fn error_and_cancelled_states_render() {
        let mut screen = screen();
        screen.form_mut().input = "definitely-missing.pdf".to_owned();
        assert!(screen.run_blocking(FormAction::Inspect).is_err());
        render(&mut screen);
        screen.form_mut().input = String::new();
        assert!(screen.run_blocking(FormAction::Fill).is_err());
        render(&mut screen);
    }

    #[test]
    fn flatten_requires_confirmation_before_a_task_exists() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let input = form_fixture(dir.path())?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        let refused = screen.build_task(FormAction::Flatten);
        assert!(refused.is_err());
        if let Err(err) = refused {
            assert_eq!(err.exit_code(), 2);
        }
        screen.flatten_confirmed = true;
        assert!(screen.build_task(FormAction::Flatten).is_ok());
        Ok(())
    }

    #[test]
    fn logical_tab_matches_the_document_order() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = form_fixture(dir.path())?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        screen.run_blocking(FormAction::Inspect)?;
        let order = screen.tab_order().to_vec();
        assert!(order.len() >= 7);
        for expected in order.iter().skip(1) {
            assert_eq!(screen.tab_traversal.next_tab(), Some(expected));
        }
        assert_eq!(screen.tab_traversal.next_tab(), order.first());
        assert_eq!(screen.tab_traversal.previous_tab(), order.last());
        Ok(())
    }

    #[test]
    fn field_kind_labels_cover_every_type() {
        for kind in [
            AcroFieldKind::Text,
            AcroFieldKind::CheckBox,
            AcroFieldKind::RadioGroup,
            AcroFieldKind::ComboBox,
            AcroFieldKind::ListBox,
            AcroFieldKind::PushButton,
            AcroFieldKind::Signature,
            AcroFieldKind::Unknown,
        ] {
            assert!(!kind_label(kind).is_empty());
        }
    }

    #[test]
    fn password_protected_input_reports_the_password_state() {
        let mut screen = screen();
        screen.form_mut().input = "missing-encrypted.pdf".to_owned();
        screen.form_mut().password = "secret".to_owned();
        let context = screen.form().operation_context();
        assert!(matches!(context.password, Some(Secret { .. })));
        assert!(!format!("{context:?}").contains("secret"));
    }

    #[test]
    fn cli_and_screen_contexts_agree_on_global_options() {
        let screen = screen();
        let context = screen.form().operation_context();
        assert!(context.yes, "the GUI never prompts");
        assert!(!context.json);
        let invocation = CommandInvocation::new("form", Vec::new(), OperationContext::new());
        assert!(!invocation.context.overwrite);
    }
}
