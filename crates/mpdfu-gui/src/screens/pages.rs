//! Pages-domain screen: one hub for merge, split, extract, rotate, and mix.
//!
//! The screen renders a form for the selected tool, turns it into a
//! [`mpdfu_pages::PageTask`] through [`PagesForm`], and runs it on the
//! shared [`JobManager`] so long work never blocks the UI thread. The
//! actual document work lives in `mpdfu-pages` and is shared with the
//! CLI, so both frontends produce the same documents for the same
//! options. Every user-visible string is a [`TextId`].

use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_pages::controller::{FormInput, PagesForm, SplitFormMode};
use mpdfu_pages::options::{FormCollisionPolicy, OutlinePolicy, RotationMode};
use mpdfu_pages::{PageTool, ProgressObserver};
use mpdfu_runtime::{CommandOutcome, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager, JobProgress};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedResult = Arc<Mutex<Option<mpdfu_runtime::Result<CommandOutcome>>>>;

/// Register every screen the pages domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_pages::SCREENS {
        registry.register(*spec, |spec| Box::new(PagesScreen::new(spec)));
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

/// The pages hub screen.
#[derive(Debug)]
pub struct PagesScreen {
    spec: ScreenSpec,
    form: PagesForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedResult>,
    outcome: Option<CommandOutcome>,
    error: Option<ErrorReport>,
    cancelled: bool,
}

impl PagesScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            form: PagesForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            outcome: None,
            error: None,
            cancelled: false,
        }
    }

    /// The form behind the widgets (exposed for headless tests).
    #[must_use]
    pub fn form(&self) -> &PagesForm {
        &self.form
    }

    /// Mutable form access for tests and integration code.
    pub fn form_mut(&mut self) -> &mut PagesForm {
        &mut self.form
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
                    self.error = Some(ErrorReport::from_error(&err, t(TextId::PAGES_TITLE)));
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
                self.error = Some(ErrorReport::from_error(&err, t(TextId::PAGES_TITLE)));
                self.outcome = None;
                self.cancelled = false;
                return;
            }
        };
        let context = self.form.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t_args(TextId::PAGES_JOB_LABEL, &[("tool", self.form.tool.verb())]);
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = mpdfu_pages::execute_task(&task, &context, &mut observer);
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

    fn render_tool_picker(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::PAGES_TOOL));
            for tool in PageTool::ALL {
                ui.selectable_value(&mut self.form.tool, tool, tool_label(tool));
            }
        });
    }

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::PAGES_INPUTS));
        let per_input_pages = matches!(
            self.form.tool,
            PageTool::Merge | PageTool::Rotate | PageTool::Mix
        );
        let mut remove: Option<usize> = None;
        let mut move_up: Option<usize> = None;
        let mut move_down: Option<usize> = None;
        let count = self.form.inputs.len();
        for index in 0..count {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    let number = (index + 1).to_string();
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.form.inputs[index].path)
                            .hint_text(t(TextId::PAGES_INPUT_PATH)),
                    );
                    crate::a11y::name_text(
                        &response,
                        &t_args(TextId::PAGES_INPUT_PATH_ROW, &[("number", &number)]),
                    );
                    if per_input_pages {
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut self.form.inputs[index].pages)
                                .desired_width(110.0)
                                .hint_text(t(TextId::PAGES_INPUT_PAGES_HINT)),
                        );
                        crate::a11y::name_text(
                            &response,
                            &t_args(TextId::PAGES_INPUT_PAGES_ROW, &[("number", &number)]),
                        );
                    }
                    if ui.button(t(TextId::PAGES_MOVE_UP)).clicked() {
                        move_up = Some(index);
                    }
                    if ui.button(t(TextId::PAGES_MOVE_DOWN)).clicked() {
                        move_down = Some(index);
                    }
                    if ui.button(t(TextId::PAGES_REMOVE_INPUT)).clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            if index < self.form.inputs.len() {
                self.form.inputs.remove(index);
            }
        }
        if let Some(index) = move_up {
            if index > 0 {
                self.form.inputs.swap(index, index - 1);
            }
        }
        if let Some(index) = move_down {
            if index + 1 < self.form.inputs.len() {
                self.form.inputs.swap(index, index + 1);
            }
        }
        if ui.button(t(TextId::PAGES_ADD_INPUT)).clicked() {
            self.form.inputs.push(FormInput::default());
        }
        ui.label(
            egui::RichText::new(t(TextId::PAGES_INPUT_PAGES_HINT))
                .small()
                .weak(),
        );
    }

    fn render_options(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::PAGES_OPTIONS));
        match self.form.tool {
            PageTool::Merge => self.render_merge_options(ui),
            PageTool::Split => self.render_split_options(ui),
            PageTool::Extract => self.render_extract_options(ui),
            PageTool::Rotate => self.render_rotate_options(ui),
            PageTool::Mix => self.render_mix_options(ui),
        }
    }

    fn render_merge_options(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("pages_merge_options")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::PAGES_MERGE_OUTLINES));
                let response = egui::ComboBox::from_id_salt("pages_merge_outlines")
                    .selected_text(match self.form.merge_outlines {
                        OutlinePolicy::Keep => t(TextId::PAGES_OUTLINES_KEEP),
                        OutlinePolicy::Drop => t(TextId::PAGES_OUTLINES_DROP),
                        OutlinePolicy::Prefix => t(TextId::PAGES_OUTLINES_PREFIX),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.form.merge_outlines,
                            OutlinePolicy::Keep,
                            t(TextId::PAGES_OUTLINES_KEEP),
                        );
                        ui.selectable_value(
                            &mut self.form.merge_outlines,
                            OutlinePolicy::Drop,
                            t(TextId::PAGES_OUTLINES_DROP),
                        );
                        ui.selectable_value(
                            &mut self.form.merge_outlines,
                            OutlinePolicy::Prefix,
                            t(TextId::PAGES_OUTLINES_PREFIX),
                        );
                    });
                crate::a11y::name_combo(&response.response, t(TextId::PAGES_MERGE_OUTLINES));
                ui.end_row();

                ui.label(t(TextId::PAGES_MERGE_FORMS));
                let response = egui::ComboBox::from_id_salt("pages_merge_forms")
                    .selected_text(match self.form.merge_forms {
                        FormCollisionPolicy::Rename => t(TextId::PAGES_FORMS_RENAME),
                        FormCollisionPolicy::Drop => t(TextId::PAGES_FORMS_DROP),
                        FormCollisionPolicy::Fail => t(TextId::PAGES_FORMS_FAIL),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.form.merge_forms,
                            FormCollisionPolicy::Rename,
                            t(TextId::PAGES_FORMS_RENAME),
                        );
                        ui.selectable_value(
                            &mut self.form.merge_forms,
                            FormCollisionPolicy::Drop,
                            t(TextId::PAGES_FORMS_DROP),
                        );
                        ui.selectable_value(
                            &mut self.form.merge_forms,
                            FormCollisionPolicy::Fail,
                            t(TextId::PAGES_FORMS_FAIL),
                        );
                    });
                crate::a11y::name_combo(&response.response, t(TextId::PAGES_MERGE_FORMS));
                ui.end_row();

                ui.label(t(TextId::PAGES_BLANK_PAGES));
                let response =
                    ui.add(egui::DragValue::new(&mut self.form.blank_pages).range(0..=1000));
                crate::a11y::name_spin(&response, t(TextId::PAGES_BLANK_PAGES));
                ui.end_row();

                ui.label(t(TextId::PAGES_BLANK_AFTER));
                let response = ui.add(
                    egui::DragValue::new(&mut self.form.blank_after_input)
                        .range(0..=self.form.inputs.len()),
                );
                crate::a11y::name_spin(&response, t(TextId::PAGES_BLANK_AFTER));
                ui.end_row();

                ui.label(t(TextId::PAGES_BLANK_SIZE));
                let response = egui::ComboBox::from_id_salt("pages_blank_size")
                    .selected_text(match self.form.blank_size {
                        Some(size) if size == mpdfu_engine::PageSize::A4 => {
                            t(TextId::PAGES_SIZE_A4)
                        }
                        _ => t(TextId::PAGES_SIZE_LETTER),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.form.blank_size,
                            None,
                            t(TextId::PAGES_SIZE_LETTER),
                        );
                        ui.selectable_value(
                            &mut self.form.blank_size,
                            Some(mpdfu_engine::PageSize::A4),
                            t(TextId::PAGES_SIZE_A4),
                        );
                    });
                crate::a11y::name_combo(&response.response, t(TextId::PAGES_BLANK_SIZE));
                ui.end_row();
            });
    }

    fn render_split_options(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("pages_split_options")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::PAGES_SPLIT_MODE));
                let response = egui::ComboBox::from_id_salt("pages_split_mode")
                    .selected_text(split_mode_label(self.form.split_mode))
                    .show_ui(ui, |ui| {
                        for mode in [
                            SplitFormMode::At,
                            SplitFormMode::Every,
                            SplitFormMode::TargetSize,
                            SplitFormMode::Bookmarks,
                        ] {
                            ui.selectable_value(
                                &mut self.form.split_mode,
                                mode,
                                split_mode_label(mode),
                            );
                        }
                    });
                crate::a11y::name_combo(&response.response, t(TextId::PAGES_SPLIT_MODE));
                ui.end_row();

                match self.form.split_mode {
                    SplitFormMode::At => {
                        ui.label(t(TextId::PAGES_SPLIT_AT));
                        // i18n-exempt: page-range syntax example, not copy.
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut self.form.split_at).hint_text("1-3,5"),
                        );
                        crate::a11y::name_text(&response, t(TextId::PAGES_SPLIT_AT));
                        ui.end_row();
                    }
                    SplitFormMode::Every => {
                        ui.label(t(TextId::PAGES_SPLIT_EVERY));
                        let response = ui.add(
                            egui::DragValue::new(&mut self.form.split_every).range(1..=100_000),
                        );
                        crate::a11y::name_spin(&response, t(TextId::PAGES_SPLIT_EVERY));
                        ui.end_row();
                    }
                    SplitFormMode::TargetSize => {
                        ui.label(t(TextId::PAGES_SPLIT_TARGET));
                        let response = ui.add(
                            egui::DragValue::new(&mut self.form.split_target_bytes)
                                .range(1..=u64::from(u32::MAX)),
                        );
                        crate::a11y::name_spin(&response, t(TextId::PAGES_SPLIT_TARGET));
                        ui.end_row();
                    }
                    SplitFormMode::Bookmarks => {
                        ui.label(t(TextId::PAGES_BOOKMARK_LEVEL));
                        let response = ui
                            .add(egui::DragValue::new(&mut self.form.bookmark_level).range(1..=32));
                        crate::a11y::name_spin(&response, t(TextId::PAGES_BOOKMARK_LEVEL));
                        ui.end_row();
                        ui.label(t(TextId::PAGES_BOOKMARK_REGEX));
                        let response =
                            ui.add(egui::TextEdit::singleline(&mut self.form.bookmark_regex));
                        crate::a11y::name_text(&response, t(TextId::PAGES_BOOKMARK_REGEX));
                        ui.end_row();
                    }
                }
            });
    }

    fn render_extract_options(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("pages_extract_options")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::PAGES_EXTRACT_PAGES));
                // i18n-exempt: page-range syntax example, not copy.
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.extract_pages)
                        .hint_text("1-3,7,9-11"),
                );
                crate::a11y::name_text(&response, t(TextId::PAGES_EXTRACT_PAGES));
                ui.end_row();
                ui.checkbox(
                    &mut self.form.extract_separate,
                    t(TextId::PAGES_EXTRACT_SEPARATE),
                );
                ui.end_row();
            });
    }

    fn render_rotate_options(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("pages_rotate_options")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::PAGES_ROTATE_ANGLE));
                let response = egui::ComboBox::from_id_salt("pages_rotate_angle")
                    .selected_text(format!("{}", self.form.rotate_angle))
                    .show_ui(ui, |ui| {
                        for angle in [0_i32, 90, 180, 270] {
                            ui.selectable_value(
                                &mut self.form.rotate_angle,
                                angle,
                                format!("{angle}"),
                            );
                        }
                    });
                crate::a11y::name_combo(&response.response, t(TextId::PAGES_ROTATE_ANGLE));
                ui.end_row();
                ui.label(t(TextId::PAGES_ROTATE_MODE));
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut self.form.rotate_mode,
                        RotationMode::Absolute,
                        t(TextId::PAGES_ROTATE_ABSOLUTE),
                    );
                    ui.radio_value(
                        &mut self.form.rotate_mode,
                        RotationMode::Delta,
                        t(TextId::PAGES_ROTATE_DELTA),
                    );
                });
                ui.end_row();
            });
    }

    fn render_mix_options(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.form.mix_reverse, t(TextId::PAGES_MIX_REVERSE));
    }

    fn render_output_options(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::PAGES_OUTPUT));
        egui::Grid::new("pages_output_options")
            .num_columns(2)
            .show(ui, |ui| {
                if self.form.tool != PageTool::Rotate {
                    ui.label(t(TextId::PAGES_OUT_STEM));
                    let response = ui.add(egui::TextEdit::singleline(&mut self.form.output_stem));
                    crate::a11y::name_text(&response, t(TextId::PAGES_OUT_STEM));
                    ui.end_row();
                }
                ui.label(t(TextId::PAGES_OUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.out_dir)
                        .hint_text(t(TextId::PAGES_OUT_DIR_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::PAGES_OUT_DIR));
                ui.end_row();
                ui.label(t(TextId::PAGES_PASSWORD));
                let response =
                    ui.add(egui::TextEdit::singleline(&mut self.form.password).password(true));
                crate::a11y::name_text(&response, t(TextId::PAGES_PASSWORD));
                ui.end_row();
            });
        ui.checkbox(&mut self.form.overwrite, t(TextId::PAGES_OVERWRITE));
        ui.checkbox(&mut self.form.dry_run, t(TextId::PAGES_DRY_RUN));
    }

    fn render_actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let run = ui.add_enabled(self.job.is_none(), egui::Button::new(t(TextId::PAGES_RUN)));
            if run.clicked() {
                self.start_run();
            }
            let cancel = ui.add_enabled(
                self.job.is_some(),
                egui::Button::new(t(TextId::PAGES_CANCEL)),
            );
            if cancel.clicked() {
                self.request_cancel();
            }
        });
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
                ui.label(egui::RichText::new(t(TextId::PAGES_IDLE)).weak());
            }
        }
    }

    fn render_result(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::PAGES_RESULT));
        if self.cancelled {
            ui.label(t(TextId::PAGES_CANCELLED));
        }
        if let Some(error) = &self.error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
            ui.collapsing(t(TextId::ERROR_DETAILS), |ui| {
                ui.code(&error.technical);
            });
        }
        if let Some(outcome) = &self.outcome {
            ui.label(&outcome.summary);
            let heading = if self.form.dry_run {
                TextId::PAGES_PLAN_ONLY
            } else {
                TextId::PAGES_OUTPUTS
            };
            ui.label(egui::RichText::new(t(heading)).strong());
            if outcome.outputs.is_empty() {
                ui.label(t(TextId::PAGES_NO_OUTPUTS));
            }
            for output in &outcome.outputs {
                ui.monospace(output.display().to_string());
            }
            if !outcome.warnings.is_empty() {
                ui.collapsing(t(TextId::PAGES_WARNINGS), |ui| {
                    for warning in &outcome.warnings {
                        ui.label(warning);
                    }
                });
            }
        }
    }
}

fn tool_label(tool: PageTool) -> &'static str {
    match tool {
        PageTool::Merge => t(TextId::PAGES_TOOL_MERGE),
        PageTool::Split => t(TextId::PAGES_TOOL_SPLIT),
        PageTool::Extract => t(TextId::PAGES_TOOL_EXTRACT),
        PageTool::Rotate => t(TextId::PAGES_TOOL_ROTATE),
        PageTool::Mix => t(TextId::PAGES_TOOL_MIX),
    }
}

fn split_mode_label(mode: SplitFormMode) -> &'static str {
    match mode {
        SplitFormMode::At => t(TextId::PAGES_SPLIT_AT),
        SplitFormMode::Every => t(TextId::PAGES_SPLIT_EVERY),
        SplitFormMode::TargetSize => t(TextId::PAGES_SPLIT_TARGET),
        SplitFormMode::Bookmarks => t(TextId::PAGES_SPLIT_BOOKMARKS),
    }
}

impl ScreenView for PagesScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        egui::ScrollArea::vertical()
            .id_salt("pages_screen_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                ui.label(t(TextId::PAGES_SUBTITLE));
                ui.separator();
                self.render_tool_picker(ui);
                ui.separator();
                self.render_inputs(ui);
                ui.separator();
                self.render_options(ui);
                ui.separator();
                self.render_output_options(ui);
                ui.separator();
                self.render_actions(ui);
                self.render_result(ui);
            });
    }
}

#[cfg(test)]
impl PagesScreen {
    /// Run the form synchronously, as the headless tests do.
    ///
    /// # Errors
    /// Returns the domain error for an invalid form or a failed operation.
    pub fn run_blocking(&mut self) -> mpdfu_runtime::Result<CommandOutcome> {
        let mut observer = mpdfu_pages::NoopObserver;
        let result = self.form.run(&mut observer);
        match &result {
            Ok(outcome) => self.outcome = Some(outcome.clone()),
            Err(err) => {
                self.error = Some(ErrorReport::from_error(err, t(TextId::PAGES_TITLE)));
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::PagesScreen;
    use crate::a11y::test_support::{
        assert_named_role, assert_reached, assert_toggled, assert_value, render_frames,
    };
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_pages::PageTool;
    use mpdfu_pages::controller::{FormInput, PagesForm};
    use mpdfu_runtime::{CommandInvocation, OperationContext};

    /// Minimal original PDF with `page_widths.len()` pages, each with its
    /// own media-box width so page order can be proven from inspection.
    fn raw_pdf(page_widths: &[f64]) -> Vec<u8> {
        let mut objects: Vec<(u32, String)> = Vec::new();
        let page_ids: Vec<u32> = (0..page_widths.len())
            .map(|index| 3 + u32::try_from(index).unwrap_or(0) * 2)
            .collect();
        let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        objects.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                page_ids.len()
            ),
        ));
        for (index, width) in page_widths.iter().enumerate() {
            let page_id = 3 + u32::try_from(index).unwrap_or(0) * 2;
            let content_id = page_id + 1;
            let content = format!("BT /F1 12 Tf 50 700 Td (page {}) Tj ET", index + 1);
            objects.push((
                page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} 792] /Contents {content_id} 0 R /Resources << >> >>"
                ),
            ));
            objects.push((
                content_id,
                format!(
                    "<< /Length {} >>\nstream\n{content}\nendstream",
                    content.len()
                ),
            ));
        }
        let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets: Vec<(u32, usize)> = Vec::new();
        for (number, body) in &objects {
            offsets.push((*number, out.len()));
            out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref_start = out.len();
        let size = objects.iter().map(|(number, _)| *number).max().unwrap_or(0) + 1;
        out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for number in 1..size {
            let offset = offsets
                .iter()
                .find(|(candidate, _)| *candidate == number)
                .map_or(0, |(_, offset)| *offset);
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    fn screen() -> PagesScreen {
        let registry = default_registry();
        assert!(registry.find("pages").is_some());
        PagesScreen::new(mpdfu_pages::SCREENS[0])
    }

    fn render(screen: &mut PagesScreen) {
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
    fn every_tool_renders_headlessly() {
        let mut screen = screen();
        for tool in PageTool::ALL {
            screen.form_mut().tool = tool;
            render(&mut screen);
        }
    }

    /// Headless AccessKit conformance for the whole pages hub: every tool
    /// selector, action button and toggle exposes a bundle name/role/state and
    /// Tab reaches the primary controls. Removing a label breaks this test.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts names, roles, states and focus for the pages hub"
    )]
    fn pages_controls_expose_names_roles_states_and_focus() {
        let mut screen = screen();
        screen.form_mut().inputs.push(FormInput::default());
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

        // The names must come from the bundle, not inline literals.
        assert_ne!(t(TextId::PAGES_RUN), TextId::PAGES_RUN.key());
        assert_ne!(t(TextId::PAGES_ADD_INPUT), TextId::PAGES_ADD_INPUT.key());
        let button = egui::accesskit::Role::Button;
        for tool in PageTool::ALL {
            assert_named_role(&snapshot, super::tool_label(tool), button);
        }
        for label in [
            t(TextId::PAGES_RUN),
            t(TextId::PAGES_ADD_INPUT),
            t(TextId::PAGES_REMOVE_INPUT),
            t(TextId::PAGES_MOVE_UP),
            t(TextId::PAGES_MOVE_DOWN),
        ] {
            assert_named_role(&snapshot, label, button);
        }
        // Every input row has a distinct programmatic name, so a repeated
        // "File path" can never be ambiguous to a screen reader. The row name
        // contains the visible hint text (label-in-name, WCAG 2.5.3).
        for number in ["1", "2"] {
            for id in [TextId::PAGES_INPUT_PATH_ROW, TextId::PAGES_INPUT_PAGES_ROW] {
                let name = crate::i18n::t_args(id, &[("number", number)]);
                assert_named_role(&snapshot, &name, egui::accesskit::Role::TextInput);
                assert_value(&snapshot, &name, "");
            }
            let path_name =
                crate::i18n::t_args(TextId::PAGES_INPUT_PATH_ROW, &[("number", number)]);
            assert!(
                path_name
                    .to_lowercase()
                    .contains(&t(TextId::PAGES_INPUT_PATH).to_lowercase()),
                "accessible name {path_name:?} must contain the visible hint {:?}",
                t(TextId::PAGES_INPUT_PATH)
            );
        }
        for id in [TextId::PAGES_OUT_STEM, TextId::PAGES_OUT_DIR] {
            assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
        }
        assert_named_role(
            &snapshot,
            t(TextId::PAGES_PASSWORD),
            egui::accesskit::Role::PasswordInput,
        );
        let unchecked = egui::accesskit::Toggled::False;
        assert_toggled(&snapshot, t(TextId::PAGES_OVERWRITE), unchecked);
        assert_toggled(&snapshot, t(TextId::PAGES_DRY_RUN), unchecked);
        assert!(
            snapshot.has_text(t(TextId::PAGES_INPUTS)),
            "the input-list heading must be exposed; labels: {:?}",
            snapshot.labels()
        );
        assert_reached(&snapshot, super::tool_label(PageTool::Merge));
        assert_reached(&snapshot, t(TextId::PAGES_RUN));
        assert!(
            snapshot.reached().len() >= 5,
            "Tab must cross many controls; focused: {:?}",
            snapshot.focused
        );
        assert!(
            snapshot.interactive_roles().len() >= 3,
            "expected several interactive roles; got {:?}",
            snapshot.interactive_roles()
        );
    }

    #[test]
    fn form_defaults_match_the_controller() {
        let screen = screen();
        assert_eq!(screen.form(), &PagesForm::default());
    }

    #[test]
    fn screen_controller_matches_cli_dispatch() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("doc.pdf");
        std::fs::write(&input, raw_pdf(&[300.0, 310.0, 320.0]))?;
        let cli_dir = dir.path().join("cli");
        let gui_dir = dir.path().join("gui");
        std::fs::create_dir_all(&cli_dir)?;
        std::fs::create_dir_all(&gui_dir)?;
        let input_arg = input.display().to_string();

        let mut context = OperationContext::new();
        context.out_dir = Some(cli_dir);
        let cli_outcome = mpdfu_pages::cli::dispatch(&CommandInvocation::new(
            "extract",
            vec![
                input_arg.clone(),
                "--pages".to_owned(),
                "1-2".to_owned(),
                "--out".to_owned(),
                "same".to_owned(),
            ],
            context,
        ))?;

        let mut screen = screen();
        *screen.form_mut() = PagesForm {
            tool: PageTool::Extract,
            inputs: vec![FormInput {
                path: input_arg,
                pages: String::new(),
            }],
            extract_pages: "1-2".to_owned(),
            output_stem: "same".to_owned(),
            out_dir: gui_dir.display().to_string(),
            ..PagesForm::default()
        };
        let gui_outcome = screen.run_blocking()?;

        assert_eq!(cli_outcome.outputs.len(), 1);
        assert_eq!(gui_outcome.outputs.len(), 1);
        assert_eq!(
            cli_outcome.outputs[0].file_name(),
            gui_outcome.outputs[0].file_name()
        );
        assert_eq!(
            std::fs::read(&cli_outcome.outputs[0])?,
            std::fs::read(&gui_outcome.outputs[0])?
        );
        Ok(())
    }
}
