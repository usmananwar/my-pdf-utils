//! Editing-domain screen: the visual compare workspace.
//!
//! The domain crate owns the compare engine and the screen spec; this module
//! pairs the spec with a renderer. The screen:
//!
//! - takes two document paths (with optional passwords) and starts
//!   [`mpdfu_editing::compare`] on the shared [`JobManager`], so the UI thread
//!   never runs the comparison itself;
//! - shows the result as a side-by-side view or an overlay with an adjustable
//!   opacity slider, with synchronized page navigation and zoom (switching
//!   views never reloads the documents or re-renders the page);
//! - lists every navigable difference (regions, page-count, page-size,
//!   one-sided pages, render errors); selecting an entry jumps both views to
//!   its page and highlights its region;
//! - can export the difference report to a user-chosen local JSON or CSV path
//!   through the runtime atomic-write API (no network anywhere).
//!
//! Display rendering is on demand for the visible page pair only, through the
//! [`CompareSession`] the worker returns; the comparison itself is fully
//! backgrounded and cancellable. Every user-visible string is a [`TextId`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_editing::compare::model::{
    COMPARE_DPI, CompareReport, DiffRegion, PageDimensions, PageSide, PageStatus, PixelRect,
};
use mpdfu_editing::insert::controller::InsertForm;
use mpdfu_editing::insert::model::{InsertObserver, InsertOperation, InsertOutcome, InsertTool};
use mpdfu_editing::insert::ops::execute_job;
use mpdfu_editing::insert::presets::InsertPresets;
use mpdfu_editing::{CompareObserver, CompareOutcome, CompareSession, CompareTask};
use mpdfu_engine::{LinkHighlight, StandardFont, TextPreset};
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::error::ErrorCategory;
use mpdfu_runtime::{MpdfuError, Result, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{Job, JobContext, JobId, JobManager, JobProgress};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedOutcome = Arc<Mutex<Option<Result<CompareOutcome>>>>;

/// Shared slot for a finished Insert job.
type SharedInsertOutcome = Arc<Mutex<Option<Result<InsertOutcome>>>>;

/// Zoom limits for the page views.
const MIN_ZOOM: f32 = 0.25;
/// Upper zoom bound.
const MAX_ZOOM: f32 = 4.0;
/// Zoom change per button press.
const ZOOM_STEP: f32 = 0.25;

/// Register every screen the editing domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_editing::SCREENS {
        registry.register(*spec, |spec| Box::new(EditingScreen::new(spec)));
    }
}

/// Which comparison view is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareView {
    /// Left and right pages next to each other.
    #[default]
    SideBySide,
    /// Both pages drawn on top of each other, right page at the opacity.
    Overlay,
}

/// Which workspace of the editing screen is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditingMode {
    /// Visual document comparison.
    #[default]
    Compare,
    /// Insert tools (watermark, header/footer, page numbers, content, flatten).
    Insert,
}

/// Raw text fields of the compare form.
///
/// The password fields are redacted in `Debug` output; they are never logged
/// and never stored in a report.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CompareForm {
    /// Left document path.
    pub left_path: String,
    /// Right document path.
    pub right_path: String,
    /// Left document password (empty = none).
    pub left_password: String,
    /// Right document password (empty = none).
    pub right_password: String,
}

impl std::fmt::Debug for CompareForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompareForm")
            .field("left_path", &self.left_path)
            .field("right_path", &self.right_path)
            .field("left_password", &"[redacted]")
            .field("right_password", &"[redacted]")
            .finish()
    }
}

/// One navigable row of the difference list.
#[derive(Debug, Clone, PartialEq)]
pub enum DiffEntry {
    /// The documents have different page counts.
    PageCount {
        /// Left page count.
        left: u32,
        /// Right page count.
        right: u32,
    },
    /// A page pair with exactly different sizes.
    PageSize {
        /// 1-based page index.
        page: u32,
        /// Left size.
        left: Option<PageDimensions>,
        /// Right size.
        right: Option<PageDimensions>,
    },
    /// A page present in only one document.
    OneSided {
        /// 1-based page index.
        page: u32,
        /// The document that has the page.
        side: PageSide,
    },
    /// A page pair that could not be rendered.
    RenderError {
        /// 1-based page index.
        page: u32,
    },
    /// One qualifying difference region.
    Region {
        /// The detected region (carries page, side, and bounding box).
        region: DiffRegion,
    },
}

impl DiffEntry {
    /// Page this entry navigates to (page-count entries go to page 1).
    #[must_use]
    pub fn page(&self) -> u32 {
        match self {
            Self::PageCount { .. } => 1,
            Self::PageSize { page, .. }
            | Self::OneSided { page, .. }
            | Self::RenderError { page }
            | Self::Region {
                region: DiffRegion { page, .. },
            } => *page,
        }
    }

    /// Region rectangle when this entry is a region.
    #[must_use]
    pub fn rect(&self) -> Option<PixelRect> {
        match self {
            Self::Region { region } => Some(region.rect),
            _ => None,
        }
    }
}

/// Outcome of the last export attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportStatus {
    /// The report was written to this path.
    Saved(PathBuf),
    /// The write failed; the detail is the runtime error text.
    Failed(String),
    /// The chosen path is one of the compared documents.
    SameAsInput,
}

/// Rendered textures for one aligned page index.
struct PageTextures {
    page: u32,
    left: Option<egui::TextureHandle>,
    right: Option<egui::TextureHandle>,
}

impl std::fmt::Debug for PageTextures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageTextures")
            .field("page", &self.page)
            .field("left", &self.left.is_some())
            .field("right", &self.right.is_some())
            .finish()
    }
}

/// How a finished worker reports its terminal state.
enum Terminal {
    Succeeded,
    Cancelled,
    Failed(String),
}

/// Worker-side observer bridging domain progress to a GUI job.
struct JobCompareObserver {
    ctx: JobContext,
}

impl CompareObserver for JobCompareObserver {
    fn progress(&mut self, done: u32, total: u32, _message: &str) {
        self.ctx.progress(done, total);
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

impl JobCompareObserver {
    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

/// Worker-side observer bridging Insert progress to a GUI job.
struct JobInsertObserver {
    ctx: JobContext,
}

impl InsertObserver for JobInsertObserver {
    fn progress(&mut self, done: u32, total: u32, _message: &str) {
        self.ctx.progress(done, total);
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

impl JobInsertObserver {
    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

/// The editing screen, hosting the visual compare workspace.
#[derive(Debug)]
pub struct EditingScreen {
    spec: ScreenSpec,
    form: CompareForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedOutcome>,
    report: Option<CompareReport>,
    session: Option<CompareSession>,
    error: Option<ErrorReport>,
    cancelled: bool,
    view: CompareView,
    overlay_opacity: f32,
    current_page: u32,
    zoom: f32,
    entries: Vec<DiffEntry>,
    selected_entry: Option<usize>,
    textures: Option<PageTextures>,
    export_path: String,
    export_status: Option<ExportStatus>,
    // ---- Insert workspace ----
    mode: EditingMode,
    insert_form: InsertForm,
    insert_job: Option<JobId>,
    insert_shared: Option<SharedInsertOutcome>,
    insert_outcome: Option<InsertOutcome>,
    insert_error: Option<ErrorReport>,
    insert_cancelled: bool,
    insert_presets: InsertPresets,
    insert_recent: Vec<InsertOperation>,
    insert_status: Option<String>,
}

impl EditingScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            form: CompareForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            report: None,
            session: None,
            error: None,
            cancelled: false,
            view: CompareView::default(),
            overlay_opacity: 0.5,
            current_page: 1,
            zoom: 1.0,
            entries: Vec::new(),
            selected_entry: None,
            textures: None,
            export_path: String::new(),
            export_status: None,
            mode: EditingMode::default(),
            insert_form: InsertForm::default(),
            insert_job: None,
            insert_shared: None,
            insert_outcome: None,
            insert_error: None,
            insert_cancelled: false,
            insert_presets: InsertPresets::from_env(),
            insert_recent: Vec::new(),
            insert_status: None,
        }
    }

    // ---- job plumbing ---------------------------------------------------

    fn poll_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(Job::status) else {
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
                self.install_outcome(outcome);
                self.error = None;
                self.cancelled = false;
            }
            Some(Err(error)) if error.category() == ErrorCategory::Cancelled => {
                self.cancelled = true;
                self.error = None;
            }
            Some(Err(error)) => {
                self.cancelled = false;
                self.error = Some(ErrorReport::from_error(
                    &error,
                    t(TextId::COMPARE_JOB_LABEL),
                ));
            }
            None => {}
        }
    }

    fn install_outcome(&mut self, outcome: CompareOutcome) {
        self.entries = entries_from_report(&outcome.report);
        self.current_page = 1;
        self.selected_entry = None;
        self.textures = None;
        self.export_status = None;
        self.report = Some(outcome.report);
        self.session = Some(outcome.session);
    }

    fn start_compare(&mut self) {
        let left_path = self.form.left_path.trim();
        let right_path = self.form.right_path.trim();
        if left_path.is_empty() || right_path.is_empty() {
            self.error = Some(ErrorReport::from_error(
                &MpdfuError::usage(t(TextId::COMPARE_NEED_INPUTS)),
                t(TextId::COMPARE_JOB_LABEL),
            ));
            return;
        }
        let task = CompareTask::new(PathBuf::from(left_path), PathBuf::from(right_path));
        let left_password = password_value(&self.form.left_password).map(str::to_owned);
        let right_password = password_value(&self.form.right_password).map(str::to_owned);
        // A new run supersedes the previous result: clear it now so a failed
        // or cancelled re-run can never leave an old report looking current.
        self.report = None;
        self.session = None;
        self.entries.clear();
        self.selected_entry = None;
        self.textures = None;
        self.export_status = None;
        self.current_page = 1;
        self.error = None;
        self.cancelled = false;
        let shared: SharedOutcome = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let id = self.jobs.spawn(t(TextId::COMPARE_JOB_LABEL), move |ctx| {
            let mut observer = JobCompareObserver { ctx };
            let result = mpdfu_editing::compare_documents(
                &task,
                left_password.as_deref(),
                right_password.as_deref(),
                &mut observer,
            );
            let terminal = match &result {
                Ok(_) => Terminal::Succeeded,
                Err(error) if error.category() == ErrorCategory::Cancelled => Terminal::Cancelled,
                Err(error) => Terminal::Failed(error.to_string()),
            };
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(result);
            }
            observer.finish(terminal);
        });
        self.shared = Some(shared);
        self.job = Some(id);
        self.error = None;
        self.cancelled = false;
    }

    fn request_cancel(&mut self) {
        if let Some(id) = self.job {
            self.jobs.request_cancel(id);
        }
    }

    // ---- insert job plumbing --------------------------------------------

    fn poll_insert_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.insert_job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(Job::status) else {
            return;
        };
        if !status.is_terminal() {
            return;
        }
        let result = self
            .insert_shared
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.insert_job = None;
        match result {
            Some(Ok(outcome)) => {
                self.insert_outcome = Some(outcome);
                self.insert_error = None;
                self.insert_cancelled = false;
                self.refresh_insert_recent();
            }
            Some(Err(error)) if error.category() == ErrorCategory::Cancelled => {
                self.insert_cancelled = true;
                self.insert_error = None;
            }
            Some(Err(error)) => {
                self.insert_cancelled = false;
                self.insert_error =
                    Some(ErrorReport::from_error(&error, t(TextId::INSERT_JOB_LABEL)));
            }
            None => {}
        }
    }

    fn start_insert(&mut self) {
        let job = match self.insert_form.job() {
            Ok(job) => job,
            Err(error) => {
                self.insert_error =
                    Some(ErrorReport::from_error(&error, t(TextId::INSERT_JOB_LABEL)));
                return;
            }
        };
        let context = self.insert_form.context();
        self.insert_outcome = None;
        self.insert_error = None;
        self.insert_cancelled = false;
        let shared: SharedInsertOutcome = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let id = self.jobs.spawn(t(TextId::INSERT_JOB_LABEL), move |ctx| {
            let mut observer = JobInsertObserver { ctx };
            let result = execute_job(&job, &context, &mut observer);
            let terminal = match &result {
                Ok(_) => Terminal::Succeeded,
                Err(error) if error.category() == ErrorCategory::Cancelled => Terminal::Cancelled,
                Err(error) => Terminal::Failed(error.to_string()),
            };
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(result);
            }
            observer.finish(terminal);
        });
        self.insert_shared = Some(shared);
        self.insert_job = Some(id);
    }

    fn request_insert_cancel(&mut self) {
        if let Some(id) = self.insert_job {
            self.jobs.request_cancel(id);
        }
    }

    fn save_insert_preset(&mut self) {
        let name = self.insert_form.preset_name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let result = self
            .insert_form
            .operation()
            .and_then(|operation| self.insert_presets.save(&name, &operation));
        self.insert_status = Some(match result {
            Ok(()) => t_args(TextId::INSERT_PRESET_SAVED, &[("name", &name)]),
            Err(error) => error.to_string(),
        });
    }

    fn load_insert_preset(&mut self) {
        let name = self.insert_form.preset_name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        match self.insert_presets.load(&name) {
            Ok(Some(operation)) => {
                self.insert_form.apply_operation(&operation);
                self.insert_status = Some(t_args(TextId::INSERT_PRESET_LOADED, &[("name", &name)]));
            }
            Ok(None) => {
                self.insert_status =
                    Some(t_args(TextId::INSERT_PRESET_MISSING, &[("name", &name)]));
            }
            Err(error) => self.insert_status = Some(error.to_string()),
        }
    }

    fn refresh_insert_recent(&mut self) {
        self.insert_recent = self.insert_presets.recent().unwrap_or_default();
    }

    fn load_recent_operation(&mut self, index: usize) {
        if let Some(operation) = self.insert_recent.get(index).cloned() {
            self.insert_form.apply_operation(&operation);
        }
    }

    // ---- rendering ------------------------------------------------------

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::COMPARE_INPUTS));
        egui::Grid::new("compare_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::COMPARE_LEFT_FILE));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.left_path)
                        .hint_text(t(TextId::COMPARE_PATH_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::COMPARE_LEFT_PASSWORD));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.left_password)
                        .password(true)
                        .hint_text(t(TextId::COMPARE_PASSWORD_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::COMPARE_RIGHT_FILE));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.right_path)
                        .hint_text(t(TextId::COMPARE_PATH_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::COMPARE_RIGHT_PASSWORD));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.right_password)
                        .password(true)
                        .hint_text(t(TextId::COMPARE_PASSWORD_HINT)),
                );
                ui.end_row();
            });
    }

    fn render_actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let start = ui.add_enabled(
                self.job.is_none(),
                egui::Button::new(t(TextId::COMPARE_START)),
            );
            if start.clicked() {
                self.start_compare();
            }
            let cancel = ui.add_enabled(
                self.job.is_some(),
                egui::Button::new(t(TextId::COMPARE_CANCEL)),
            );
            if cancel.clicked() {
                self.request_cancel();
            }
        });
        match self.job.and_then(|id| self.jobs.get(id)) {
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
                ui.label(egui::RichText::new(t(TextId::COMPARE_IDLE)).weak());
            }
        }
    }

    fn render_status(&mut self, ui: &mut egui::Ui) {
        if self.cancelled {
            ui.label(t(TextId::COMPARE_CANCELLED));
        }
        if let Some(error) = &self.error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
            ui.collapsing(t(TextId::ERROR_DETAILS), |ui| {
                ui.code(&error.technical);
            });
        }
    }

    fn render_summary(&self, ui: &mut egui::Ui) {
        let Some(report) = &self.report else {
            return;
        };
        ui.separator();
        ui.label(t_args(
            TextId::COMPARE_SUMMARY,
            &[
                ("regions", &report.summary.region_count.to_string()),
                ("pages", &report.summary.pages_with_regions.to_string()),
                ("sizes", &report.summary.size_mismatch_pages.to_string()),
                ("one_sided", &report.summary.one_sided_pages.to_string()),
            ],
        ));
        if report.summary.identical {
            ui.label(t(TextId::COMPARE_IDENTICAL));
        }
    }

    fn aligned_pages(&self) -> u32 {
        self.report
            .as_ref()
            .map_or(1, |report| report.page_count.aligned_pages().max(1))
    }

    fn go_to_page(&mut self, page: u32) {
        let page = page.clamp(1, self.aligned_pages());
        if page != self.current_page {
            self.current_page = page;
            self.textures = None;
        }
    }

    fn render_view_controls(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::COMPARE_VIEW));
            ui.radio_value(
                &mut self.view,
                CompareView::SideBySide,
                t(TextId::COMPARE_VIEW_SIDE_BY_SIDE),
            );
            ui.radio_value(
                &mut self.view,
                CompareView::Overlay,
                t(TextId::COMPARE_VIEW_OVERLAY),
            );
        });
        if self.view == CompareView::Overlay {
            ui.add(
                egui::Slider::new(&mut self.overlay_opacity, 0.0..=1.0)
                    .text(t(TextId::COMPARE_OVERLAY_OPACITY)),
            );
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::COMPARE_PAGE_PREV)).clicked() {
                self.go_to_page(self.current_page.saturating_sub(1));
            }
            ui.label(t_args(
                TextId::COMPARE_PAGE_INDICATOR,
                &[
                    ("page", &self.current_page.to_string()),
                    ("total", &self.aligned_pages().to_string()),
                ],
            ));
            if ui.button(t(TextId::COMPARE_PAGE_NEXT)).clicked() {
                self.go_to_page(self.current_page.saturating_add(1));
            }
            ui.separator();
            if ui.button(t(TextId::COMPARE_ZOOM_OUT)).clicked() {
                self.zoom = (self.zoom - ZOOM_STEP).clamp(MIN_ZOOM, MAX_ZOOM);
            }
            ui.label(t_args(
                TextId::COMPARE_ZOOM,
                &[("percent", &format!("{:.0}", self.zoom * 100.0))],
            ));
            if ui.button(t(TextId::COMPARE_ZOOM_IN)).clicked() {
                self.zoom = (self.zoom + ZOOM_STEP).clamp(MIN_ZOOM, MAX_ZOOM);
            }
            if ui.button(t(TextId::COMPARE_ZOOM_RESET)).clicked() {
                self.zoom = 1.0;
            }
        });
    }

    /// Ensure the textures for the current page exist, rendering them on
    /// demand through the session (bounded engine render, one page pair).
    fn ensure_textures(&mut self, ctx: &egui::Context) {
        let page = self.current_page;
        if self.textures.as_ref().is_some_and(|tex| tex.page == page) {
            return;
        }
        let (Some(session), Some(report)) = (&self.session, &self.report) else {
            return;
        };
        let Some(page_result) = report.pages.get(page.saturating_sub(1) as usize) else {
            return;
        };
        let load = |side: PageSide, exists: bool, name: &str| {
            if !exists {
                return None;
            }
            let rendered = session.render(side, page, COMPARE_DPI).ok()?;
            let size = [
                usize::try_from(rendered.width_px).unwrap_or(usize::MAX),
                usize::try_from(rendered.height_px).unwrap_or(usize::MAX),
            ];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &rendered.rgba8);
            Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
        };
        let left = load(
            PageSide::Left,
            page_result.left.is_some(),
            &format!("compare-left-{page}"),
        );
        let right = load(
            PageSide::Right,
            page_result.right.is_some(),
            &format!("compare-right-{page}"),
        );
        self.textures = Some(PageTextures { page, left, right });
    }

    fn render_view(&mut self, ui: &mut egui::Ui) {
        self.ensure_textures(ui.ctx());
        let Some(report) = &self.report else {
            return;
        };
        let page = self.current_page;
        let Some(page_result) = report.pages.get(page.saturating_sub(1) as usize) else {
            ui.label(t(TextId::COMPARE_NO_PAGE_DATA));
            return;
        };
        let left_name = file_name(&self.form.left_path);
        let right_name = file_name(&self.form.right_path);
        let left_exists = page_result.left.is_some();
        let right_exists = page_result.right.is_some();
        let regions: Vec<DiffRegion> = page_result.regions.clone();
        let selected = self.selected_rect();
        let textures = &self.textures;
        let left_texture = textures.as_ref().and_then(|tex| tex.left.as_ref());
        let right_texture = textures.as_ref().and_then(|tex| tex.right.as_ref());

        egui::ScrollArea::both()
            .id_salt("compare_page_view")
            .max_height(520.0)
            .show(ui, |ui| {
                let union_width = union_width_px(left_texture, right_texture);
                match self.view {
                    CompareView::SideBySide => {
                        let column =
                            ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0).max(80.0);
                        let scale = (column / union_width).min(1.0) * self.zoom;
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(column);
                                ui.label(if left_exists {
                                    t_args(TextId::COMPARE_LEFT_LABEL, &[("name", left_name)])
                                } else {
                                    t(TextId::COMPARE_ONLY_RIGHT).to_owned()
                                });
                                paint_page(
                                    ui,
                                    left_texture,
                                    scale,
                                    &regions,
                                    selected,
                                    TextId::A11Y_COMPARE_LEFT_IMAGE,
                                );
                            });
                            ui.vertical(|ui| {
                                ui.set_width(column);
                                ui.label(if right_exists {
                                    t_args(TextId::COMPARE_RIGHT_LABEL, &[("name", right_name)])
                                } else {
                                    t(TextId::COMPARE_ONLY_LEFT).to_owned()
                                });
                                paint_page(
                                    ui,
                                    right_texture,
                                    scale,
                                    &regions,
                                    selected,
                                    TextId::A11Y_COMPARE_RIGHT_IMAGE,
                                );
                            });
                        });
                    }
                    CompareView::Overlay => {
                        let scale = (ui.available_width() / union_width).min(1.0) * self.zoom;
                        paint_overlay(
                            ui,
                            left_texture,
                            right_texture,
                            self.overlay_opacity,
                            scale,
                            &regions,
                            selected,
                        );
                    }
                }
            });
    }

    fn selected_rect(&self) -> Option<PixelRect> {
        let index = self.selected_entry?;
        self.entries.get(index).and_then(DiffEntry::rect)
    }

    fn render_difference_list(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::COMPARE_DIFFERENCES));
        if self.entries.is_empty() {
            ui.label(t(TextId::COMPARE_NO_DIFFERENCES));
            return;
        }
        let mut clicked: Option<usize> = None;
        egui::ScrollArea::vertical()
            .id_salt("compare_difference_list")
            .max_height(240.0)
            .show(ui, |ui| {
                ui.label(egui::RichText::new(t(TextId::A11Y_COMPARE_DIFFERENCE_LIST)).weak());
                for (index, entry) in self.entries.iter().enumerate() {
                    let selected = self.selected_entry == Some(index);
                    if ui.selectable_label(selected, entry_label(entry)).clicked() {
                        clicked = Some(index);
                    }
                }
            });
        if let Some(index) = clicked {
            self.select_entry(index);
        }
    }

    fn select_entry(&mut self, index: usize) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        let page = entry.page();
        self.selected_entry = Some(index);
        self.go_to_page(page);
    }

    fn render_export(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::COMPARE_EXPORT));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.export_path)
                    .hint_text(t(TextId::COMPARE_EXPORT_HINT)),
            );
            let enabled = self.report.is_some();
            if ui
                .add_enabled(enabled, egui::Button::new(t(TextId::COMPARE_EXPORT_BUTTON)))
                .clicked()
            {
                self.export_report();
            }
        });
        match &self.export_status {
            Some(ExportStatus::Saved(path)) => {
                ui.label(t_args(
                    TextId::COMPARE_EXPORT_OK,
                    &[("path", &path.display().to_string())],
                ));
            }
            Some(ExportStatus::Failed(detail)) => {
                ui.label(
                    egui::RichText::new(t_args(
                        TextId::COMPARE_EXPORT_FAILED,
                        &[("detail", detail)],
                    ))
                    .color(ui.visuals().error_fg_color),
                );
            }
            Some(ExportStatus::SameAsInput) => {
                ui.label(
                    egui::RichText::new(t(TextId::COMPARE_EXPORT_SAME_AS_INPUT))
                        .color(ui.visuals().error_fg_color),
                );
            }
            None => {}
        }
    }

    fn export_report(&mut self) {
        let Some(report) = &self.report else {
            return;
        };
        let path = PathBuf::from(self.export_path.trim());
        if path.as_os_str().is_empty() {
            return;
        }
        let left_input = PathBuf::from(self.form.left_path.trim());
        let right_input = PathBuf::from(self.form.right_path.trim());
        if paths_equivalent(&path, &left_input) || paths_equivalent(&path, &right_input) {
            self.export_status = Some(ExportStatus::SameAsInput);
            return;
        }
        self.export_status = Some(match write_report(report, &path) {
            Ok(()) => ExportStatus::Saved(path),
            Err(error) => ExportStatus::Failed(error.to_string()),
        });
    }

    fn render_help(ui: &mut egui::Ui) {
        ui.separator();
        ui.collapsing(t(TextId::COMPARE_HELP_TITLE), |ui| {
            ui.label(t(TextId::COMPARE_HELP_BODY));
            ui.label(t(TextId::COMPARE_HELP_PARAMETERS));
            for id in [
                TextId::COMPARE_HELP_LIMIT_VISUAL,
                TextId::COMPARE_HELP_LIMIT_ANTIALIAS,
                TextId::COMPARE_HELP_LIMIT_SIZE,
                TextId::COMPARE_HELP_LIMIT_CONTENT,
            ] {
                ui.label(format!("\u{2022} {}", t(id)));
            }
        });
        ui.collapsing(t(TextId::COMPARE_OTHER_TOOLS), |ui| {
            ui.label(t(TextId::COMPARE_OTHER_TOOLS_BODY));
            ui.add_enabled(false, egui::Button::new(t(TextId::SCREEN_NOT_IMPLEMENTED)));
        });
    }
}

// ---------------------------------------------------------------------------
// Insert workspace rendering
// ---------------------------------------------------------------------------

/// Every placement preset, in reading order.
const POSITIONS: [TextPreset; 9] = [
    TextPreset::TopLeft,
    TextPreset::TopCenter,
    TextPreset::TopRight,
    TextPreset::MiddleLeft,
    TextPreset::Center,
    TextPreset::MiddleRight,
    TextPreset::BottomLeft,
    TextPreset::BottomCenter,
    TextPreset::BottomRight,
];

/// Localized label of a tool.
fn tool_label(tool: InsertTool) -> String {
    t(match tool {
        InsertTool::Watermark => TextId::INSERT_TOOL_WATERMARK,
        InsertTool::HeaderFooter => TextId::INSERT_TOOL_HEADER_FOOTER,
        InsertTool::PageNumbers => TextId::INSERT_TOOL_PAGE_NUMBERS,
        InsertTool::InsertPages => TextId::INSERT_TOOL_INSERT_PAGES,
        InsertTool::InsertImage => TextId::INSERT_TOOL_INSERT_IMAGE,
        InsertTool::InsertLink => TextId::INSERT_TOOL_INSERT_LINK,
        InsertTool::Flatten => TextId::INSERT_TOOL_FLATTEN,
    })
    .to_owned()
}

fn position_label(preset: TextPreset) -> String {
    t(match preset {
        TextPreset::TopLeft => TextId::INSERT_POSITION_TOP_LEFT,
        TextPreset::TopCenter => TextId::INSERT_POSITION_TOP_CENTER,
        TextPreset::TopRight => TextId::INSERT_POSITION_TOP_RIGHT,
        TextPreset::MiddleLeft => TextId::INSERT_POSITION_MIDDLE_LEFT,
        TextPreset::Center => TextId::INSERT_POSITION_CENTER,
        TextPreset::MiddleRight => TextId::INSERT_POSITION_MIDDLE_RIGHT,
        TextPreset::BottomLeft => TextId::INSERT_POSITION_BOTTOM_LEFT,
        TextPreset::BottomCenter => TextId::INSERT_POSITION_BOTTOM_CENTER,
        TextPreset::BottomRight => TextId::INSERT_POSITION_BOTTOM_RIGHT,
    })
    .to_owned()
}

fn font_label(font: StandardFont) -> String {
    t(match font {
        StandardFont::Helvetica => TextId::INSERT_FONT_HELVETICA,
        StandardFont::HelveticaBold => TextId::INSERT_FONT_HELVETICA_BOLD,
        StandardFont::HelveticaOblique => TextId::INSERT_FONT_HELVETICA_OBLIQUE,
        StandardFont::TimesRoman => TextId::INSERT_FONT_TIMES,
        StandardFont::TimesBold => TextId::INSERT_FONT_TIMES_BOLD,
        StandardFont::TimesItalic => TextId::INSERT_FONT_TIMES_ITALIC,
        StandardFont::Courier => TextId::INSERT_FONT_COURIER,
        StandardFont::CourierBold => TextId::INSERT_FONT_COURIER_BOLD,
    })
    .to_owned()
}

fn highlight_label(highlight: LinkHighlight) -> String {
    t(match highlight {
        LinkHighlight::None => TextId::INSERT_HIGHLIGHT_NONE,
        LinkHighlight::Invert => TextId::INSERT_HIGHLIGHT_INVERT,
        LinkHighlight::Outline => TextId::INSERT_HIGHLIGHT_OUTLINE,
        LinkHighlight::Push => TextId::INSERT_HIGHLIGHT_PUSH,
    })
    .to_owned()
}

fn position_combo(ui: &mut egui::Ui, id: &str, value: &mut TextPreset) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(position_label(*value))
        .show_ui(ui, |ui| {
            for preset in POSITIONS {
                ui.selectable_value(value, preset, position_label(preset));
            }
        });
}

fn font_combo(ui: &mut egui::Ui, id: &str, value: &mut StandardFont) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(font_label(*value))
        .show_ui(ui, |ui| {
            for font in mpdfu_editing::insert::ops::FONT_CHOICES {
                ui.selectable_value(value, *font, font_label(*font));
            }
        });
}

fn highlight_combo(ui: &mut egui::Ui, id: &str, value: &mut LinkHighlight) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(highlight_label(*value))
        .show_ui(ui, |ui| {
            for highlight in mpdfu_editing::insert::ops::HIGHLIGHT_CHOICES {
                ui.selectable_value(value, *highlight, highlight_label(*highlight));
            }
        });
}

fn alignment_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut mpdfu_editing::insert::model::TextAlignment,
) {
    use mpdfu_editing::insert::model::TextAlignment;
    egui::ComboBox::from_id_salt(id)
        .selected_text(match *value {
            TextAlignment::Left => t(TextId::INSERT_ALIGN_LEFT),
            TextAlignment::Center => t(TextId::INSERT_ALIGN_CENTER),
            TextAlignment::Right => t(TextId::INSERT_ALIGN_RIGHT),
        })
        .show_ui(ui, |ui| {
            for (option, label) in [
                (TextAlignment::Left, TextId::INSERT_ALIGN_LEFT),
                (TextAlignment::Center, TextId::INSERT_ALIGN_CENTER),
                (TextAlignment::Right, TextId::INSERT_ALIGN_RIGHT),
            ] {
                ui.selectable_value(value, option, t(label));
            }
        });
}

fn color_row(ui: &mut egui::Ui, id: &str, color: &mut [f64; 3]) {
    ui.horizontal(|ui| {
        ui.label(t(TextId::INSERT_COLOR));
        ui.push_id(id, |ui| {
            for (index, label) in [
                TextId::INSERT_COLOR_R,
                TextId::INSERT_COLOR_G,
                TextId::INSERT_COLOR_B,
            ]
            .into_iter()
            .enumerate()
            {
                ui.add(
                    egui::DragValue::new(&mut color[index])
                        .speed(0.01)
                        .range(0.0..=1.0)
                        .prefix(format!("{}: ", t(label))),
                );
            }
        });
    });
}

fn font_size_row(ui: &mut egui::Ui, id: &str, size: &mut f64) {
    ui.label(t(TextId::INSERT_SIZE));
    ui.push_id(id, |ui| {
        ui.add(egui::DragValue::new(size).speed(0.5).range(1.0..=1000.0));
    });
}

impl EditingScreen {
    fn render_mode_selector(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::EDITING_MODE));
            ui.selectable_value(
                &mut self.mode,
                EditingMode::Compare,
                t(TextId::EDITING_MODE_COMPARE),
            );
            ui.selectable_value(
                &mut self.mode,
                EditingMode::Insert,
                t(TextId::EDITING_MODE_INSERT),
            );
        });
    }

    fn render_compare(&mut self, ui: &mut egui::Ui) {
        ui.label(t(TextId::COMPARE_SUBTITLE));
        ui.separator();
        self.render_inputs(ui);
        self.render_actions(ui);
        self.render_status(ui);
        self.render_summary(ui);
        if self.report.is_some() {
            self.render_view_controls(ui);
            self.render_view(ui);
            self.render_difference_list(ui);
            self.render_export(ui);
        }
        Self::render_help(ui);
    }

    fn render_insert_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::INSERT_INPUTS));
        ui.add(
            egui::TextEdit::multiline(&mut self.insert_form.inputs)
                .hint_text(t(TextId::INSERT_INPUTS_HINT))
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal(|ui| {
            ui.label(t(TextId::INSERT_PASSWORD));
            ui.add(
                egui::TextEdit::singleline(&mut self.insert_form.password)
                    .password(true)
                    .hint_text(t(TextId::INSERT_PASSWORD_HINT)),
            );
        });
    }

    fn render_insert_tool_selector(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::INSERT_TOOL));
            for tool in InsertTool::ALL {
                ui.selectable_value(&mut self.insert_form.tool, *tool, tool_label(*tool));
            }
        });
    }

    fn render_insert_watermark(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_watermark_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_TEXT));
                ui.text_edit_singleline(&mut self.insert_form.watermark_text);
                ui.end_row();
                ui.label(t(TextId::INSERT_IMAGE));
                ui.text_edit_singleline(&mut self.insert_form.watermark_image);
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.watermark_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_POSITION));
                position_combo(ui, "wm_position", &mut self.insert_form.watermark_position);
                ui.end_row();
                font_size_row(ui, "wm_size", &mut self.insert_form.watermark_size);
                ui.end_row();
                ui.label(t(TextId::INSERT_FONT));
                font_combo(ui, "wm_font", &mut self.insert_form.watermark_font);
                ui.end_row();
                ui.label(t(TextId::INSERT_OPACITY));
                ui.add(egui::Slider::new(
                    &mut self.insert_form.watermark_opacity,
                    0.0..=1.0,
                ));
                ui.end_row();
                ui.label(t(TextId::INSERT_ROTATION));
                ui.add(
                    egui::DragValue::new(&mut self.insert_form.watermark_rotation)
                        .speed(1.0)
                        .range(-360.0..=360.0),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_SCALE));
                ui.add(egui::Slider::new(
                    &mut self.insert_form.watermark_scale,
                    0.05..=1.0,
                ));
                ui.end_row();
            });
        color_row(ui, "wm_color", &mut self.insert_form.watermark_color);
    }

    fn render_insert_header_footer(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_header_footer_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_HEADER));
                ui.text_edit_singleline(&mut self.insert_form.header);
                ui.end_row();
                ui.label(t(TextId::INSERT_FOOTER));
                ui.text_edit_singleline(&mut self.insert_form.footer);
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.header_footer_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_ALIGN));
                alignment_combo(
                    ui,
                    "hf_align",
                    &mut self.insert_form.header_footer_alignment,
                );
                ui.end_row();
                font_size_row(ui, "hf_size", &mut self.insert_form.header_footer_size);
                ui.end_row();
                ui.label(t(TextId::INSERT_FONT));
                font_combo(ui, "hf_font", &mut self.insert_form.header_footer_font);
                ui.end_row();
                for (label, value) in [
                    (
                        TextId::INSERT_MARGIN_TOP,
                        &mut self.insert_form.header_footer_margin_top,
                    ),
                    (
                        TextId::INSERT_MARGIN_BOTTOM,
                        &mut self.insert_form.header_footer_margin_bottom,
                    ),
                    (
                        TextId::INSERT_MARGIN_LEFT,
                        &mut self.insert_form.header_footer_margin_left,
                    ),
                    (
                        TextId::INSERT_MARGIN_RIGHT,
                        &mut self.insert_form.header_footer_margin_right,
                    ),
                ] {
                    ui.label(t(label));
                    ui.add(egui::DragValue::new(value).speed(1.0).range(0.0..=1000.0));
                    ui.end_row();
                }
            });
        color_row(ui, "hf_color", &mut self.insert_form.header_footer_color);
    }

    fn render_insert_page_numbers(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_page_numbers_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_NUMBER_FORMAT));
                ui.text_edit_singleline(&mut self.insert_form.number_format);
                ui.end_row();
                ui.label(t(TextId::INSERT_NUMBER_START));
                ui.add(
                    egui::DragValue::new(&mut self.insert_form.number_start).range(1..=u32::MAX),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_POSITION));
                position_combo(ui, "pn_position", &mut self.insert_form.number_position);
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.number_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                ui.end_row();
                font_size_row(ui, "pn_size", &mut self.insert_form.number_size);
                ui.end_row();
                ui.label(t(TextId::INSERT_FONT));
                font_combo(ui, "pn_font", &mut self.insert_form.number_font);
                ui.end_row();
            });
        color_row(ui, "pn_color", &mut self.insert_form.number_color);
    }

    fn render_insert_pages(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_pages_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_SOURCE));
                ui.text_edit_singleline(&mut self.insert_form.insert_source);
                ui.end_row();
                ui.label(t(TextId::INSERT_SOURCE_PAGES));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.insert_source_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_INSERT_POSITION));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.insert_position)
                        .hint_text(t(TextId::INSERT_POSITION_HINT)),
                );
                ui.end_row();
            });
    }

    fn render_insert_image(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_image_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_IMAGE));
                ui.text_edit_singleline(&mut self.insert_form.insert_image);
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.insert_image_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_POSITION));
                position_combo(
                    ui,
                    "ii_position",
                    &mut self.insert_form.insert_image_placement,
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_WIDTH));
                ui.text_edit_singleline(&mut self.insert_form.insert_image_width);
                ui.end_row();
                ui.label(t(TextId::INSERT_HEIGHT));
                ui.text_edit_singleline(&mut self.insert_form.insert_image_height);
                ui.end_row();
                ui.label(t(TextId::INSERT_OPACITY));
                ui.add(egui::Slider::new(
                    &mut self.insert_form.insert_image_opacity,
                    0.0..=1.0,
                ));
                ui.end_row();
            });
    }

    fn render_insert_link(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_link_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_URL));
                ui.text_edit_singleline(&mut self.insert_form.link_url);
                ui.end_row();
                ui.label(t(TextId::INSERT_REGION));
                ui.text_edit_singleline(&mut self.insert_form.link_region);
                ui.end_row();
                ui.label(t(TextId::INSERT_LINK_TEXT));
                ui.text_edit_singleline(&mut self.insert_form.link_text);
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.link_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_BORDER_WIDTH));
                ui.add(
                    egui::DragValue::new(&mut self.insert_form.link_border_width)
                        .speed(0.1)
                        .range(0.0..=100.0),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_HIGHLIGHT));
                highlight_combo(ui, "il_highlight", &mut self.insert_form.link_highlight);
                ui.end_row();
            });
        color_row(ui, "il_color", &mut self.insert_form.link_border_color);
        ui.checkbox(
            &mut self.insert_form.link_flatten,
            t(TextId::INSERT_FLATTEN_LINKS),
        );
    }

    fn render_insert_flatten(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.insert_form.flatten_forms, t(TextId::INSERT_FORMS));
        ui.checkbox(
            &mut self.insert_form.flatten_annotations,
            t(TextId::INSERT_ANNOTATIONS),
        );
        ui.checkbox(&mut self.insert_form.flatten_links, t(TextId::INSERT_LINKS));
        ui.checkbox(
            &mut self.insert_form.flatten_confirmed,
            t(TextId::INSERT_FLATTEN_CONFIRM),
        );
    }

    fn render_insert_output(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::INSERT_OUTPUT));
        egui::Grid::new("insert_output_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_OUT_DIR));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.out_dir)
                        .hint_text(t(TextId::INSERT_OUT_DIR_HINT)),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_OUTPUT));
                ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.output)
                        .hint_text(t(TextId::INSERT_OUTPUT_HINT)),
                );
                ui.end_row();
            });
        ui.checkbox(&mut self.insert_form.overwrite, t(TextId::INSERT_OVERWRITE));
        ui.checkbox(&mut self.insert_form.dry_run, t(TextId::INSERT_DRY_RUN));
        if self.insert_form.tool != InsertTool::Flatten {
            ui.checkbox(&mut self.insert_form.flatten, t(TextId::INSERT_FLATTEN));
        }
    }

    fn render_insert_presets(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::INSERT_PRESETS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::INSERT_PRESET_NAME));
            ui.text_edit_singleline(&mut self.insert_form.preset_name);
            if ui.button(t(TextId::INSERT_PRESET_SAVE)).clicked() {
                self.save_insert_preset();
            }
            if ui.button(t(TextId::INSERT_PRESET_LOAD)).clicked() {
                self.load_insert_preset();
            }
        });
        if let Some(status) = &self.insert_status {
            ui.label(status);
        }
        let mut clicked: Option<usize> = None;
        ui.collapsing(t(TextId::INSERT_RECENT), |ui| {
            if self.insert_recent.is_empty() {
                ui.label(t(TextId::INSERT_NO_RECENT));
                return;
            }
            for (index, operation) in self.insert_recent.iter().enumerate() {
                if ui
                    .selectable_label(false, tool_label(operation.tool()))
                    .clicked()
                {
                    clicked = Some(index);
                }
            }
        });
        if let Some(index) = clicked {
            self.load_recent_operation(index);
        }
    }

    fn render_insert_preview(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::INSERT_PREVIEW));
        let preview = self.insert_form.preview(
            &mpdfu_editing::insert::text::SystemClock,
            u32::try_from(self.insert_form.input_paths().len())
                .unwrap_or(1)
                .max(1),
        );
        ui.label(egui::RichText::new(preview).monospace());
        ui.label(egui::RichText::new(t(TextId::INSERT_PREVIEW_NOTE)).weak());
    }

    fn render_insert_actions(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal(|ui| {
            let run = ui.add_enabled(
                self.insert_job.is_none(),
                egui::Button::new(t(TextId::INSERT_RUN)),
            );
            if run.clicked() {
                self.start_insert();
            }
            let cancel = ui.add_enabled(
                self.insert_job.is_some(),
                egui::Button::new(t(TextId::INSERT_CANCEL)),
            );
            if cancel.clicked() {
                self.request_insert_cancel();
            }
        });
        match self.insert_job.and_then(|id| self.jobs.get(id)) {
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
                ui.label(egui::RichText::new(t(TextId::INSERT_IDLE)).weak());
            }
        }
    }

    fn render_insert_status(&mut self, ui: &mut egui::Ui) {
        if self.insert_cancelled {
            ui.label(t(TextId::INSERT_CANCELLED));
        }
        if let Some(error) = &self.insert_error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
            ui.collapsing(t(TextId::ERROR_DETAILS), |ui| {
                ui.code(&error.technical);
            });
        }
        let Some(outcome) = &self.insert_outcome else {
            return;
        };
        ui.separator();
        ui.heading(t(TextId::INSERT_RESULT));
        ui.label(&outcome.summary);
        if outcome.planned {
            ui.label(t(TextId::INSERT_PLAN_ONLY));
        }
        ui.label(t(TextId::INSERT_OUTPUTS));
        if outcome.outputs.is_empty() {
            ui.label(t(TextId::INSERT_NO_OUTPUTS));
        } else {
            for output in &outcome.outputs {
                ui.label(output.display().to_string());
            }
        }
        if !outcome.warnings.is_empty() {
            ui.label(t(TextId::INSERT_WARNINGS));
            for warning in &outcome.warnings {
                ui.label(warning);
            }
        }
    }

    fn render_insert(&mut self, ui: &mut egui::Ui) {
        ui.label(t(TextId::INSERT_SUBTITLE));
        ui.separator();
        self.render_insert_inputs(ui);
        self.render_insert_tool_selector(ui);
        ui.separator();
        match self.insert_form.tool {
            InsertTool::Watermark => self.render_insert_watermark(ui),
            InsertTool::HeaderFooter => self.render_insert_header_footer(ui),
            InsertTool::PageNumbers => self.render_insert_page_numbers(ui),
            InsertTool::InsertPages => self.render_insert_pages(ui),
            InsertTool::InsertImage => self.render_insert_image(ui),
            InsertTool::InsertLink => self.render_insert_link(ui),
            InsertTool::Flatten => self.render_insert_flatten(ui),
        }
        self.render_insert_output(ui);
        self.render_insert_presets(ui);
        self.render_insert_preview(ui);
        self.render_insert_actions(ui);
        self.render_insert_status(ui);
    }
}

impl ScreenView for EditingScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        self.poll_insert_job();
        egui::ScrollArea::vertical()
            .id_salt("editing_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                self.render_mode_selector(ui);
                ui.separator();
                match self.mode {
                    EditingMode::Compare => self.render_compare(ui),
                    EditingMode::Insert => self.render_insert(ui),
                }
            });
    }
}

/// Everything in the report as a flat, navigable list.
fn entries_from_report(report: &CompareReport) -> Vec<DiffEntry> {
    let mut entries = Vec::new();
    if !report.page_count.equal {
        entries.push(DiffEntry::PageCount {
            left: report.page_count.left,
            right: report.page_count.right,
        });
    }
    for page in &report.pages {
        match page.status {
            PageStatus::OnlyLeft => entries.push(DiffEntry::OneSided {
                page: page.page,
                side: PageSide::Left,
            }),
            PageStatus::OnlyRight => entries.push(DiffEntry::OneSided {
                page: page.page,
                side: PageSide::Right,
            }),
            PageStatus::Compared => {}
        }
        if page.size_mismatch {
            entries.push(DiffEntry::PageSize {
                page: page.page,
                left: page.left,
                right: page.right,
            });
        }
        if page.render_error.is_some() {
            entries.push(DiffEntry::RenderError { page: page.page });
        }
        for region in &page.regions {
            entries.push(DiffEntry::Region {
                region: region.clone(),
            });
        }
    }
    entries
}

/// Localized label of one difference entry.
fn entry_label(entry: &DiffEntry) -> String {
    match entry {
        DiffEntry::PageCount { left, right } => t_args(
            TextId::COMPARE_ENTRY_PAGE_COUNT,
            &[("left", &left.to_string()), ("right", &right.to_string())],
        ),
        DiffEntry::PageSize { page, left, right } => t_args(
            TextId::COMPARE_ENTRY_PAGE_SIZE,
            &[
                ("page", &page.to_string()),
                (
                    "left",
                    &left.map_or_else(
                        || t(TextId::COMMON_NONE).to_owned(),
                        PageDimensions::describe,
                    ),
                ),
                (
                    "right",
                    &right.map_or_else(
                        || t(TextId::COMMON_NONE).to_owned(),
                        PageDimensions::describe,
                    ),
                ),
            ],
        ),
        DiffEntry::OneSided { page, side } => t_args(
            TextId::COMPARE_ENTRY_ONE_SIDED,
            &[
                ("page", &page.to_string()),
                (
                    "side",
                    match side {
                        PageSide::Left => t(TextId::COMPARE_SIDE_LEFT),
                        PageSide::Right => t(TextId::COMPARE_SIDE_RIGHT),
                        PageSide::Both => t(TextId::COMPARE_SIDE_BOTH),
                    },
                ),
            ],
        ),
        DiffEntry::RenderError { page } => t_args(
            TextId::COMPARE_ENTRY_RENDER_ERROR,
            &[("page", &page.to_string())],
        ),
        DiffEntry::Region { region } => t_args(
            TextId::COMPARE_ENTRY_REGION,
            &[
                ("page", &region.page.to_string()),
                ("x", &region.rect.x.to_string()),
                ("y", &region.rect.y.to_string()),
                ("width", &region.rect.width.to_string()),
                ("height", &region.rect.height.to_string()),
            ],
        ),
    }
}

/// File name of a path, falling back to the whole text.
fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or(path)
}

/// A password field value: empty means "no password", anything else is used
/// verbatim (passwords may legitimately contain spaces).
fn password_value(text: &str) -> Option<&str> {
    if text.is_empty() { None } else { Some(text) }
}

/// Widest rendered page of the two textures, in pixels.
// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    reason = "page pixel sizes are capped far below f32's exact integer range"
)]
fn union_width_px(left: Option<&egui::TextureHandle>, right: Option<&egui::TextureHandle>) -> f32 {
    let left = left.map_or(0.0, |texture| texture.size()[0] as f32);
    let right = right.map_or(0.0, |texture| texture.size()[0] as f32);
    left.max(right).max(1.0)
}

/// Paint one rendered page with its difference outlines.
// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    reason = "page pixel sizes are capped far below f32's exact integer range"
)]
fn paint_page(
    ui: &mut egui::Ui,
    texture: Option<&egui::TextureHandle>,
    scale: f32,
    regions: &[DiffRegion],
    selected: Option<PixelRect>,
    accessible_name: TextId,
) {
    let Some(texture) = texture else {
        ui.label(t(TextId::COMPARE_NO_PAGE_DATA));
        return;
    };
    let size = texture.size();
    let page_size = egui::vec2(size[0] as f32 * scale, size[1] as f32 * scale);
    let (rect, response) = ui.allocate_exact_size(page_size, egui::Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Image, true, t(accessible_name))
    });
    let painter = ui.painter_at(rect);
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    paint_region_outlines(ui, &painter, rect, scale, regions, selected);
}

/// Paint the overlay view: left page, then right page tinted by the opacity
/// slider, then the difference outlines.
// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    // i18n-exempt: clippy allow reason, not UI copy.
    reason = "page pixel sizes are capped and the opacity rounds to an 8-bit alpha"
)]
fn paint_overlay(
    ui: &mut egui::Ui,
    left: Option<&egui::TextureHandle>,
    right: Option<&egui::TextureHandle>,
    opacity: f32,
    scale: f32,
    regions: &[DiffRegion],
    selected: Option<PixelRect>,
) {
    if left.is_none() && right.is_none() {
        ui.label(t(TextId::COMPARE_NO_PAGE_DATA));
        return;
    }
    let union = union_width_px(left, right);
    let height = left
        .map_or(0.0, |texture| texture.size()[1] as f32)
        .max(right.map_or(0.0, |texture| texture.size()[1] as f32));
    let size = egui::vec2(union * scale, height * scale);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Image,
            true,
            t(TextId::A11Y_COMPARE_OVERLAY_IMAGE),
        )
    });
    let painter = ui.painter_at(rect);
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some(left) = left {
        let left_size = left.size();
        let left_rect = egui::Rect::from_min_size(
            rect.min,
            egui::vec2(left_size[0] as f32 * scale, left_size[1] as f32 * scale),
        );
        painter.image(left.id(), left_rect, uv, egui::Color32::WHITE);
    }
    if let Some(right) = right {
        let right_size = right.size();
        let right_rect = egui::Rect::from_min_size(
            rect.min,
            egui::vec2(right_size[0] as f32 * scale, right_size[1] as f32 * scale),
        );
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        painter.image(
            right.id(),
            right_rect,
            uv,
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
        );
    }
    paint_region_outlines(ui, &painter, rect, scale, regions, selected);
}

/// Stroke every region and emphasise the selected one.
// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    reason = "region coordinates are capped far below f32's exact integer range"
)]
fn paint_region_outlines(
    ui: &egui::Ui,
    painter: &egui::Painter,
    origin: egui::Rect,
    scale: f32,
    regions: &[DiffRegion],
    selected: Option<PixelRect>,
) {
    for region in regions {
        let region_rect = egui::Rect::from_min_size(
            origin.min + egui::vec2(region.rect.x as f32 * scale, region.rect.y as f32 * scale),
            egui::vec2(
                region.rect.width as f32 * scale,
                region.rect.height as f32 * scale,
            ),
        );
        let is_selected = selected == Some(region.rect);
        let (color, width) = if is_selected {
            (ui.visuals().selection.bg_fill, 3.0)
        } else {
            (ui.visuals().warn_fg_color, 1.5)
        };
        painter.rect_stroke(
            region_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(width, color),
            egui::StrokeKind::Outside,
        );
    }
}

/// Write a report to a local path atomically (JSON unless the extension is
/// `.csv`). The user explicitly chose the path, so replacing an existing file
/// is allowed - except that the caller refuses input paths beforehand.
fn write_report(report: &CompareReport, path: &Path) -> Result<()> {
    let is_csv = path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
    let bytes = if is_csv {
        report.to_csv().into_bytes()
    } else {
        report.to_json()?.into_bytes()
    };
    write_atomic_with(path, &bytes, &WriteOptions::default().overwrite())
}

/// Absolute, resolved form of a path for same-target checks.
///
/// Existing paths are canonicalised (which also resolves `.`/`..` and
/// symlinks). A not-yet-created target has no canonical form, so its parent
/// directory is canonicalised and the file name appended: `out/../out/x.pdf`
/// and `out/x.pdf` compare equal even before `x.pdf` exists.
fn normalized_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
            Ok(directory) => directory.join(name),
            Err(_) => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

/// Windows path equality: case-insensitive and separator-insensitive,
/// matching what the filesystem actually treats as one file.
#[cfg(windows)]
fn same_target(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().replace('/', "\\").to_lowercase()
        == b.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Non-Windows path equality: already compared exactly by the caller.
#[cfg(not(windows))]
fn same_target(_a: &Path, _b: &Path) -> bool {
    false
}

/// Whether two paths name the same file, tolerating `.`/`..`, relative
/// spellings, symlinks (when both exist), and Windows case/separator variants.
fn paths_equivalent(a: &Path, b: &Path) -> bool {
    let a = normalized_path(a);
    let b = normalized_path(b);
    a == b || same_target(&a, &b)
}

#[cfg(test)]
impl EditingScreen {
    /// Run the form synchronously, as the headless tests do.
    fn run_blocking(&mut self) -> Result<()> {
        use mpdfu_editing::NoopCompareObserver;

        let task = CompareTask::new(
            PathBuf::from(self.form.left_path.trim()),
            PathBuf::from(self.form.right_path.trim()),
        );
        let left_password = password_value(&self.form.left_password);
        let right_password = password_value(&self.form.right_password);
        let mut observer = NoopCompareObserver;
        let outcome =
            mpdfu_editing::compare_documents(&task, left_password, right_password, &mut observer)?;
        self.install_outcome(outcome);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CompareView, DiffEntry, EditingMode, EditingScreen, ExportStatus, InsertPresets,
        InsertTool, entries_from_report, entry_label, write_report,
    };
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_editing::compare::model::{
        CompareParameters, CompareReport, CompareSummary, DiffRegion, PageComparison,
        PageCountComparison, PageDimensions, PageSide, PageSizeEntry, PageStatus, PixelRect,
    };
    use std::path::Path;

    /// Test result alias: helpers surface failures through `?` instead of
    /// `unwrap`/`expect`/`panic` (denied by workspace lints).
    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    /// Minimal original PDF with `page_count` pages, each drawing the same
    /// filled rectangle in `color`.
    fn raw_pdf(color: &str, page_count: u32) -> Vec<u8> {
        let mut objects: Vec<(u32, String)> = Vec::new();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        let page_ids: Vec<u32> = (0..page_count).map(|index| 3 + index * 2).collect();
        let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
                kids.join(" ")
            ),
        ));
        for (index, page_id) in page_ids.iter().enumerate() {
            let content = format!("{color} rg {} 20 60 40 re f", 10 + index * 5);
            let content_id = page_id + 1;
            objects.push((
                *page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {content_id} 0 R /Resources << >> >>"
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
        let size = u32::try_from(objects.len()).unwrap_or(0) + 1;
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

    fn screen() -> EditingScreen {
        let registry = default_registry();
        assert!(registry.find("editing").is_some());
        EditingScreen::new(mpdfu_editing::SCREENS[0])
    }

    fn render(screen: &mut EditingScreen) {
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

    fn loaded_screen(dir: &Path) -> TestResult<EditingScreen> {
        let left = dir.join("left.pdf");
        let right = dir.join("right.pdf");
        std::fs::write(&left, raw_pdf("1 0 0", 1))?;
        std::fs::write(&right, raw_pdf("0 1 0", 1))?;
        let mut screen = screen();
        screen.form.left_path = left.display().to_string();
        screen.form.right_path = right.display().to_string();
        screen.run_blocking()?;
        Ok(screen)
    }

    /// Poll the screen's job bridge until the job is terminal.
    fn wait_for_job(screen: &mut EditingScreen) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while screen.job.is_some() && std::time::Instant::now() < deadline {
            screen.poll_job();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn sample_report() -> CompareReport {
        CompareReport {
            parameters: CompareParameters::standard(),
            page_count: PageCountComparison::new(2, 3),
            pages: vec![
                PageComparison {
                    page: 1,
                    status: PageStatus::Compared,
                    left: Some(PageDimensions::new(612.0, 792.0)),
                    right: Some(PageDimensions::new(612.0, 792.0)),
                    size_mismatch: false,
                    regions: vec![DiffRegion {
                        page: 1,
                        side: PageSide::Both,
                        rect: PixelRect::new(10, 20, 30, 40),
                        differing_pixels: 500,
                        max_channel_delta: 200,
                    }],
                    render_error: None,
                },
                PageComparison {
                    page: 2,
                    status: PageStatus::Compared,
                    left: Some(PageDimensions::new(612.0, 792.0)),
                    right: Some(PageDimensions::new(595.0, 842.0)),
                    size_mismatch: true,
                    regions: Vec::new(),
                    render_error: None,
                },
                PageComparison {
                    page: 3,
                    status: PageStatus::OnlyRight,
                    left: None,
                    right: Some(PageDimensions::new(612.0, 792.0)),
                    size_mismatch: false,
                    regions: Vec::new(),
                    render_error: None,
                },
            ],
            page_size_entries: vec![
                PageSizeEntry::new(
                    2,
                    Some(PageDimensions::new(612.0, 792.0)),
                    Some(PageDimensions::new(595.0, 842.0)),
                ),
                PageSizeEntry::new(3, None, Some(PageDimensions::new(612.0, 792.0))),
            ],
            summary: CompareSummary {
                aligned_pages: 2,
                one_sided_pages: 1,
                size_mismatch_pages: 1,
                pages_with_regions: 1,
                region_count: 1,
                render_error_pages: 0,
                identical: false,
            },
            limitations: CompareReport::standard_limitations(),
        }
    }

    #[test]
    fn default_screen_renders_headlessly() {
        let mut screen = screen();
        render(&mut screen);
        assert!(screen.report.is_none());
        assert!(screen.entries.is_empty());
    }

    #[test]
    fn compare_run_populates_the_report_and_difference_list() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let screen = loaded_screen(dir.path())?;
        assert!(screen.report.is_some());
        assert!(screen.session.is_some());
        let Some(report) = &screen.report else {
            return Err("the report must be installed".into());
        };
        assert_eq!(report.page_count.left, 1);
        assert!(!screen.entries.is_empty());
        assert!(
            screen
                .entries
                .iter()
                .any(|entry| matches!(entry, DiffEntry::Region { .. })),
            "the planted color change must be listed"
        );
        Ok(())
    }

    #[test]
    fn view_switch_and_opacity_preserve_textures() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = loaded_screen(dir.path())?;
        render(&mut screen);
        let side_by_side_texture = screen
            .textures
            .as_ref()
            .and_then(|textures| textures.left.as_ref().map(egui::TextureHandle::id));
        assert!(side_by_side_texture.is_some());

        screen.view = CompareView::Overlay;
        screen.overlay_opacity = 0.25;
        render(&mut screen);
        assert_eq!(screen.view, CompareView::Overlay);
        assert!((screen.overlay_opacity - 0.25).abs() < f32::EPSILON);
        let overlay_texture = screen
            .textures
            .as_ref()
            .and_then(|textures| textures.left.as_ref().map(egui::TextureHandle::id));
        assert_eq!(
            side_by_side_texture, overlay_texture,
            "switching views must not reload the page"
        );

        screen.view = CompareView::SideBySide;
        render(&mut screen);
        assert_eq!(screen.view, CompareView::SideBySide);
        Ok(())
    }

    #[test]
    fn background_compare_job_completes_and_installs_the_report() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let left = dir.path().join("bg-left.pdf");
        let right = dir.path().join("bg-right.pdf");
        std::fs::write(&left, raw_pdf("1 0 0", 1))?;
        std::fs::write(&right, raw_pdf("0 1 0", 1))?;
        let mut screen = screen();
        screen.form.left_path = left.display().to_string();
        screen.form.right_path = right.display().to_string();
        screen.start_compare();
        assert!(screen.job.is_some(), "the comparison must run as a job");
        wait_for_job(&mut screen);
        assert!(screen.job.is_none(), "the job must finish");
        assert!(
            screen.report.is_some(),
            "the worker result must be installed"
        );
        assert!(screen.session.is_some());
        assert!(
            screen
                .entries
                .iter()
                .any(|entry| matches!(entry, DiffEntry::Region { .. }))
        );
        Ok(())
    }

    #[test]
    fn background_compare_job_cancels_cleanly() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let left = dir.path().join("cancel-left.pdf");
        let right = dir.path().join("cancel-right.pdf");
        std::fs::write(&left, raw_pdf("0 0 0", 30))?;
        std::fs::write(&right, raw_pdf("0 0 0", 30))?;
        let mut screen = screen();
        screen.form.left_path = left.display().to_string();
        screen.form.right_path = right.display().to_string();
        screen.start_compare();
        assert!(screen.job.is_some());
        screen.request_cancel();
        wait_for_job(&mut screen);
        assert!(screen.job.is_none(), "the job must finish after cancelling");
        assert!(screen.cancelled, "the worker must acknowledge cancellation");
        assert!(screen.report.is_none());
        Ok(())
    }

    #[test]
    fn a_new_run_clears_the_previous_report() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = loaded_screen(dir.path())?;
        assert!(screen.report.is_some());
        screen.start_compare();
        assert!(
            screen.report.is_none(),
            "starting a run must clear the previous result"
        );
        assert!(screen.session.is_none());
        assert!(screen.entries.is_empty());
        wait_for_job(&mut screen);
        assert!(screen.report.is_some(), "the new run installs its result");
        Ok(())
    }

    #[test]
    fn a_failed_run_leaves_no_stale_report() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = loaded_screen(dir.path())?;
        assert!(screen.report.is_some());
        screen.form.right_path = dir.path().join("missing.pdf").display().to_string();
        screen.start_compare();
        wait_for_job(&mut screen);
        assert!(screen.report.is_none());
        assert!(screen.session.is_none());
        assert!(screen.error.is_some(), "the failure must be presented");
        Ok(())
    }

    #[test]
    fn selecting_entries_jumps_to_their_page() {
        let mut screen = screen();
        screen.report = Some(sample_report());
        screen.entries = entries_from_report(&sample_report());
        let region_index = screen
            .entries
            .iter()
            .position(|entry| matches!(entry, DiffEntry::Region { .. }));
        assert!(region_index.is_some());
        if let Some(index) = region_index {
            screen.select_entry(index);
            assert_eq!(screen.selected_entry, Some(index));
            assert_eq!(screen.current_page, 1);
        }
        let one_sided_index = screen
            .entries
            .iter()
            .position(|entry| matches!(entry, DiffEntry::OneSided { .. }));
        assert!(one_sided_index.is_some());
        if let Some(index) = one_sided_index {
            screen.select_entry(index);
            assert_eq!(screen.current_page, 3);
            assert_eq!(screen.selected_rect(), None);
        }
    }

    #[test]
    fn difference_entries_cover_every_kind() {
        let entries = entries_from_report(&sample_report());
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, DiffEntry::PageCount { .. }))
        );
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, DiffEntry::PageSize { .. }))
        );
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, DiffEntry::OneSided { .. }))
        );
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, DiffEntry::Region { .. }))
        );
        for entry in &entries {
            assert!(!entry_label(entry).trim().is_empty());
        }
    }

    #[test]
    fn page_navigation_is_clamped() {
        let mut screen = screen();
        screen.report = Some(sample_report());
        screen.go_to_page(0);
        assert_eq!(screen.current_page, 1);
        screen.go_to_page(99);
        assert_eq!(screen.current_page, 3);
        screen.go_to_page(2);
        assert_eq!(screen.current_page, 2);
    }

    #[test]
    fn export_writes_parseable_json_and_csv() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let report = sample_report();

        let json_path = dir.path().join("report.json");
        write_report(&report, &json_path)?;
        let json = std::fs::read_to_string(&json_path)?;
        let parsed: CompareReport = serde_json::from_str(&json)?;
        assert_eq!(parsed, report);

        let csv_path = dir.path().join("report.csv");
        write_report(&report, &csv_path)?;
        let csv = std::fs::read_to_string(&csv_path)?;
        assert!(csv.starts_with(mpdfu_editing::compare::export::CSV_HEADER));
        assert!(csv.lines().count() >= 5);
        Ok(())
    }

    #[test]
    fn export_refuses_an_input_path() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = loaded_screen(dir.path())?;
        screen.export_path = screen.form.left_path.clone();
        screen.export_report();
        assert_eq!(screen.export_status, Some(ExportStatus::SameAsInput));

        // Alternate spelling through a `.` component names the same file.
        let dotted = dir.path().join(".").join("left.pdf");
        screen.export_path = dotted.display().to_string();
        screen.export_report();
        assert_eq!(screen.export_status, Some(ExportStatus::SameAsInput));

        // A not-yet-existing report path in the same folder is allowed.
        let target = dir.path().join("fresh-report.json");
        screen.export_path = target.display().to_string();
        screen.export_report();
        assert_eq!(screen.export_status, Some(ExportStatus::Saved(target)));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn export_input_guard_ignores_windows_case() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = loaded_screen(dir.path())?;
        screen.export_path = dir.path().join("LEFT.PDF").display().to_string();
        screen.export_report();
        assert_eq!(screen.export_status, Some(ExportStatus::SameAsInput));
        Ok(())
    }

    #[test]
    fn export_from_the_screen_writes_the_chosen_file() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = loaded_screen(dir.path())?;
        let target = dir.path().join("diff.json");
        screen.export_path = target.display().to_string();
        screen.export_report();
        assert_eq!(
            screen.export_status,
            Some(ExportStatus::Saved(target.clone()))
        );
        let text = std::fs::read_to_string(&target)?;
        assert!(text.starts_with('{'));
        Ok(())
    }

    #[test]
    fn help_documents_the_exact_parameters() {
        let parameters = t(TextId::COMPARE_HELP_PARAMETERS);
        for needle in ["150 dpi", "16/255", "8 px", "20 x 20 px"] {
            assert!(
                parameters.contains(needle),
                "missing {needle} in {parameters}"
            );
        }
        for id in [
            TextId::COMPARE_HELP_LIMIT_VISUAL,
            TextId::COMPARE_HELP_LIMIT_ANTIALIAS,
            TextId::COMPARE_HELP_LIMIT_SIZE,
            TextId::COMPARE_HELP_LIMIT_CONTENT,
        ] {
            assert!(!t(id).trim().is_empty());
        }
    }

    // ---- Insert workspace ------------------------------------------------

    /// Poll the insert job bridge until the job is terminal.
    fn wait_for_insert_job(screen: &mut EditingScreen) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while screen.insert_job.is_some() && std::time::Instant::now() < deadline {
            screen.poll_insert_job();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn every_insert_tool_renders_headlessly() {
        let mut screen = screen();
        screen.mode = EditingMode::Insert;
        for tool in InsertTool::ALL {
            screen.insert_form.tool = *tool;
            render(&mut screen);
        }
        // Flatten shows the destructive confirmation control.
        screen.insert_form.tool = InsertTool::Flatten;
        render(&mut screen);
    }

    #[test]
    fn insert_watermark_job_completes_and_shows_the_result() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("input.pdf");
        std::fs::write(&input, raw_pdf("0 0 0", 2))?;
        let out = tempfile::tempdir()?;
        let mut screen = screen();
        screen.mode = EditingMode::Insert;
        screen.insert_form.inputs = input.display().to_string();
        screen.insert_form.watermark_text = "GUI-MARK".to_owned();
        screen.insert_form.out_dir = out.path().display().to_string();
        screen.start_insert();
        assert!(screen.insert_job.is_some(), "the tool must run as a job");
        wait_for_insert_job(&mut screen);
        assert!(
            screen.insert_outcome.is_some(),
            "worker result must be installed; error: {:?}",
            screen.insert_error
        );
        let outcome = screen.insert_outcome.as_ref().ok_or("missing outcome")?;
        assert_eq!(outcome.outputs.len(), 1);
        assert!(outcome.outputs[0].is_file());
        Ok(())
    }

    #[test]
    fn insert_job_cancels_cleanly() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("cancel.pdf");
        std::fs::write(&input, raw_pdf("0 0 0", 40))?;
        let out = tempfile::tempdir()?;
        let mut screen = screen();
        screen.mode = EditingMode::Insert;
        screen.insert_form.inputs = input.display().to_string();
        screen.insert_form.out_dir = out.path().display().to_string();
        screen.insert_form.watermark_text = "CANCEL".to_owned();
        screen.start_insert();
        screen.request_insert_cancel();
        wait_for_insert_job(&mut screen);
        assert!(screen.insert_job.is_none());
        assert!(
            screen.insert_cancelled || screen.insert_outcome.is_some(),
            "a cancelled run reports cancellation (or finished first)"
        );
        Ok(())
    }

    #[test]
    fn flatten_runs_only_after_explicit_confirmation() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("flatten.pdf");
        std::fs::write(&input, raw_pdf("0 0 0", 1))?;
        let out = tempfile::tempdir()?;
        let mut screen = screen();
        screen.mode = EditingMode::Insert;
        screen.insert_form.tool = InsertTool::Flatten;
        screen.insert_form.inputs = input.display().to_string();
        screen.insert_form.out_dir = out.path().display().to_string();
        screen.start_insert();
        assert!(
            screen.insert_job.is_none(),
            "unconfirmed flatten must not run"
        );
        assert!(screen.insert_error.is_some());

        screen.insert_form.flatten_confirmed = true;
        screen.start_insert();
        wait_for_insert_job(&mut screen);
        assert!(
            screen.insert_outcome.is_some(),
            "confirmed flatten must run; error: {:?}",
            screen.insert_error
        );
        Ok(())
    }

    #[test]
    fn presets_save_load_and_recent_history_roundtrip_through_the_screen() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut screen = screen();
        screen.mode = EditingMode::Insert;
        screen.insert_presets = InsertPresets::new(dir.path());
        screen.insert_form.preset_name = "screen-preset".to_owned();
        screen.insert_form.watermark_text = "SAVED-TEXT".to_owned();
        screen.save_insert_preset();
        assert!(
            screen
                .insert_presets
                .list()?
                .contains(&"screen-preset".to_owned())
        );

        let operation = screen.insert_form.operation()?;
        screen.insert_presets.record_recent(&operation)?;
        screen.refresh_insert_recent();
        assert_eq!(screen.insert_recent.len(), 1, "recent settings are listed");

        screen.insert_form.watermark_text = "CHANGED".to_owned();
        screen.load_insert_preset();
        assert_eq!(screen.insert_form.watermark_text, "SAVED-TEXT");

        screen.load_recent_operation(0);
        assert_eq!(screen.insert_form.watermark_text, "SAVED-TEXT");
        Ok(())
    }
}
