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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_editing::compare::model::{
    COMPARE_DPI, CompareReport, DiffRegion, PageDimensions, PageSide, PageStatus, PixelRect,
};
use mpdfu_editing::compress::{CompressJob, CompressObserver, CompressOutcome, execute_compress};
use mpdfu_editing::edit::{
    EditSession, EditTool, GeometryScope, ImageSource, PageSelection, TextStyle,
};
use mpdfu_editing::insert::controller::InsertForm;
use mpdfu_editing::insert::model::{InsertObserver, InsertOperation, InsertOutcome, InsertTool};
use mpdfu_editing::insert::ops::execute_job;
use mpdfu_editing::insert::presets::InsertPresets;
use mpdfu_editing::redact::{RedactJob, RedactOutcome, execute_redact};
use mpdfu_editing::{
    CompareObserver, CompareOutcome, CompareSession, CompareTask, EditCommand as DomainEditCommand,
    SaveOutcome,
};
use mpdfu_engine::{
    CompressionPreview, CompressionProfile, FontCatalog, FontRequest, FontStyle, LinkHighlight,
    PageBox, PageGeometry, RedactionRect, StandardFont, TextPreset,
};
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::error::ErrorCategory;
use mpdfu_runtime::{MpdfuError, OperationContext, Result, ScreenSpec};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{Job, JobContext, JobId, JobManager, JobProgress};
use crate::screens::annotate::AnnotateWorkspace;
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedOutcome = Arc<Mutex<Option<Result<CompareOutcome>>>>;

/// Shared slot for a finished Insert job.
type SharedInsertOutcome = Arc<Mutex<Option<Result<InsertOutcome>>>>;

/// Shared slot for a finished compression job.
type SharedCompressOutcome = Arc<Mutex<Option<Result<CompressOutcome>>>>;

/// Shared slot for a finished redaction job.
type SharedRedactOutcome = Arc<Mutex<Option<Result<RedactOutcome>>>>;

/// Shared slot for a finished editing job (save or extraction).
type SharedEditOutcome = Arc<Mutex<Option<Result<EditJobResult>>>>;

/// Outcome of a background editing job.
#[derive(Debug, Clone, PartialEq)]
struct EditJobResult {
    /// Short status text to display.
    message: String,
    /// Loss or limitation notes from the domain.
    warnings: Vec<String>,
}

/// Work performed by a background editing job on a detached session fork.
#[derive(Debug, Clone, PartialEq)]
enum EditJobKind {
    /// Save a copy, optionally replacing an existing target.
    SaveAs {
        /// Destination path.
        path: PathBuf,
        /// Whether an existing target may be replaced.
        overwrite: bool,
    },
    /// Explicitly overwrite the input file.
    Overwrite {
        /// Whether the user confirmed the overwrite.
        confirmed: bool,
    },
    /// Extract pages to a new document.
    ExtractPages {
        /// 1-based pages to extract.
        pages: Vec<u32>,
        /// Destination path.
        path: PathBuf,
    },
    /// Extract embedded images into a folder.
    ExtractImages {
        /// Destination folder.
        dir: PathBuf,
    },
}

/// Worker-side observer for editing jobs.
struct JobEditObserver {
    ctx: JobContext,
}

impl JobEditObserver {
    fn progress(&mut self) {
        self.ctx.progress(1, 1);
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.ctx.is_cancelled() {
            Err(MpdfuError::cancelled(t(TextId::EDIT_JOB_LABEL)))
        } else {
            Ok(())
        }
    }

    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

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
    /// Size/quality compression with a projected output preview.
    Compress,
    /// Permanent, destructive redaction of page regions.
    Redact,
    /// Standard PDF annotation tools and inventory review.
    Annotate,
    /// In-place page-layout editor with undo/redo.
    Edit,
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

/// Worker-side observer bridging compression progress to a GUI job.
struct JobCompressObserver {
    ctx: JobContext,
}

impl CompressObserver for JobCompressObserver {
    fn progress(&mut self, done: u32, total: u32) {
        self.ctx.progress(done, total);
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

impl JobCompressObserver {
    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

/// Worker-side observer bridging redaction progress to a GUI job.
struct JobRedactObserver {
    ctx: JobContext,
}

impl mpdfu_editing::RedactObserver for JobRedactObserver {
    fn progress(&mut self, done: u32, total: u32) {
        self.ctx.progress(done, total);
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

impl JobRedactObserver {
    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

/// Texture wrapper whose `Debug` output never includes GPU handles.
#[derive(Clone)]
struct PreviewTexture(egui::TextureHandle);

impl std::fmt::Debug for PreviewTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewTexture").finish_non_exhaustive()
    }
}

/// Raw state of the compression workspace.
#[derive(Clone, PartialEq)]
pub struct CompressForm {
    /// Input document path.
    pub input: String,
    /// Document password (empty = none).
    pub password: String,
    /// Selected profile.
    pub profile: CompressionProfile,
    /// Custom image DPI.
    pub dpi: u32,
    /// Custom JPEG quality.
    pub quality: u8,
    /// Explicit output path.
    pub output: String,
    /// Output folder override.
    pub out_dir: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
}

impl Default for CompressForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            password: String::new(),
            profile: CompressionProfile::Ebook,
            dpi: 300,
            quality: 78,
            output: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
        }
    }
}

impl std::fmt::Debug for CompressForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompressForm")
            .field("input", &self.input)
            .field("password", &"[redacted]")
            .field("profile", &self.profile.as_str())
            .field("dpi", &self.dpi)
            .field("quality", &self.quality)
            .finish_non_exhaustive()
    }
}

impl CompressForm {
    /// Build the same job the CLI builds from these fields.
    ///
    /// # Errors
    /// Usage error when the profile or its knobs are invalid.
    pub fn job(&self) -> Result<CompressJob> {
        let profile = match self.profile {
            CompressionProfile::Custom { .. } => {
                CompressionProfile::custom(self.dpi, self.quality)?
            }
            other => other,
        };
        let mut job = CompressJob::new(PathBuf::from(self.input.trim()), profile);
        job.password = password_value(&self.password).map(str::to_owned);
        if !self.output.trim().is_empty() {
            job.output = Some(PathBuf::from(self.output.trim()));
        }
        Ok(job)
    }

    /// Build the shared operation context from the output flags.
    #[must_use]
    pub fn context(&self) -> OperationContext {
        OperationContext {
            out_dir: non_empty_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            ..OperationContext::new()
        }
    }

    /// Value that changes whenever a preview-affecting option changes.
    #[must_use]
    pub fn preview_key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.input,
            self.profile.as_str(),
            self.dpi,
            self.quality
        )
    }
}

/// Raw state of the redaction workspace.
#[derive(Clone, PartialEq)]
pub struct RedactForm {
    /// Input document path.
    pub input: String,
    /// Document password (empty = none).
    pub password: String,
    /// 1-based page for newly added rectangles.
    pub page: u32,
    /// Numeric rectangle text (`X,Y,W,H`).
    pub rect_text: String,
    /// Rectangles queued for redaction.
    pub rects: Vec<RedactionRect>,
    /// Rasterisation DPI.
    pub dpi: f64,
    /// Explicit output path.
    pub output: String,
    /// Output folder override.
    pub out_dir: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
    /// Explicit destructive-action confirmation.
    pub confirmed: bool,
}

impl Default for RedactForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            password: String::new(),
            page: 1,
            rect_text: String::new(),
            rects: Vec::new(),
            dpi: 240.0,
            output: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
            confirmed: false,
        }
    }
}

impl std::fmt::Debug for RedactForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedactForm")
            .field("input", &self.input)
            .field("password", &"[redacted]")
            .field("page", &self.page)
            .field("rects", &self.rects)
            .field("confirmed", &self.confirmed)
            .finish_non_exhaustive()
    }
}

impl RedactForm {
    /// Parse `rect_text` and append it for the current page.
    ///
    /// # Errors
    /// Usage error when the four values are missing or not finite numbers.
    pub fn add_rect(&mut self) -> Result<()> {
        let parts: Vec<&str> = self.rect_text.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return Err(MpdfuError::usage(t(TextId::REDACT_RECT_INVALID)));
        }
        let mut values = [0.0_f64; 4];
        for (index, part) in parts.iter().enumerate() {
            let value = part
                .parse::<f64>()
                .map_err(|_| MpdfuError::usage(t(TextId::REDACT_RECT_INVALID)))?;
            if !value.is_finite() {
                return Err(MpdfuError::usage(t(TextId::REDACT_RECT_INVALID)));
            }
            values[index] = value;
        }
        self.rects.push(RedactionRect::new(
            self.page, values[0], values[1], values[2], values[3],
        )?);
        self.rect_text.clear();
        Ok(())
    }

    /// Remove a queued rectangle by index.
    pub fn remove_rect(&mut self, index: usize) {
        if index < self.rects.len() {
            self.rects.remove(index);
        }
    }

    /// Build the same job the CLI builds from these fields.
    #[must_use]
    pub fn job(&self) -> RedactJob {
        let mut job = RedactJob::new(PathBuf::from(self.input.trim()), self.rects.clone());
        job.password = password_value(&self.password).map(str::to_owned);
        job.dpi = self.dpi;
        job.confirmed = self.confirmed;
        if !self.output.trim().is_empty() {
            job.output = Some(PathBuf::from(self.output.trim()));
        }
        job
    }

    /// Build the shared operation context from the output flags.
    #[must_use]
    pub fn context(&self) -> OperationContext {
        OperationContext {
            out_dir: non_empty_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            ..OperationContext::new()
        }
    }

    /// Value that changes whenever the page preview should be recomputed.
    #[must_use]
    pub fn preview_key(&self) -> String {
        format!("{}|{}|{}", self.input, self.page, self.dpi)
    }
}

/// One copied text run. The clipboard lives in the workspace, so it can be
/// pasted into a different open document tab.
#[derive(Debug, Clone)]
struct ClipboardObject {
    text: String,
    font_family: Option<String>,
    font_size: Option<f64>,
}

/// Keyboard-accessible state of the in-place editor. All operations have
/// numeric field equivalents; the canvas handles are a convenience only.
#[derive(Debug)]
pub struct EditWorkspace {
    input: String,
    password: String,
    sessions: BTreeMap<String, EditSession>,
    active_key: String,
    error: Option<ErrorReport>,
    status: Option<String>,
    notices: Vec<String>,
    tool: EditTool,
    selected: Vec<String>,
    resize_drag: Option<(String, egui::Pos2, f64, f64)>,
    clipboard: Vec<ClipboardObject>,
    page: u32,
    zoom: f32,
    preview: Option<(u32, PreviewTexture, f64, f64)>,
    preview_key: String,
    thumbnails: BTreeMap<(String, u32), (u64, PreviewTexture)>,
    edit_text: String,
    family: String,
    style: FontStyle,
    size: f64,
    color: [f64; 3],
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    dx: f64,
    dy: f64,
    sx: f64,
    sy: f64,
    scope: GeometryScope,
    geom_width: f64,
    geom_height: f64,
    margin: f64,
    rotation: i32,
    extract_pages: String,
    save_path: String,
    overwrite_confirmed: bool,
    last_save: Option<SaveOutcome>,
    job: Option<JobId>,
    job_kind: Option<EditJobKind>,
    job_session_key: Option<String>,
    job_revision: Option<u64>,
    shared: Option<SharedEditOutcome>,
    cancelled: bool,
    font_catalog: FontCatalog,
}

impl Default for EditWorkspace {
    fn default() -> Self {
        Self {
            input: String::new(),
            password: String::new(),
            sessions: BTreeMap::new(),
            active_key: String::new(),
            error: None,
            status: None,
            notices: Vec::new(),
            tool: EditTool::default(),
            selected: Vec::new(),
            resize_drag: None,
            clipboard: Vec::new(),
            page: 1,
            zoom: 1.0,
            preview: None,
            preview_key: String::new(),
            thumbnails: BTreeMap::new(),
            edit_text: String::new(),
            family: "Helvetica".to_owned(),
            style: FontStyle::Regular,
            size: 12.0,
            color: [0.0, 0.0, 0.0],
            x: 20.0,
            y: 60.0,
            width: 120.0,
            height: 20.0,
            dx: 10.0,
            dy: 0.0,
            sx: 1.1,
            sy: 1.0,
            scope: GeometryScope::Selected,
            geom_width: 612.0,
            geom_height: 792.0,
            margin: 36.0,
            rotation: 0,
            extract_pages: String::new(),
            save_path: String::new(),
            overwrite_confirmed: false,
            last_save: None,
            job: None,
            job_kind: None,
            job_session_key: None,
            job_revision: None,
            shared: None,
            cancelled: false,
            font_catalog: FontCatalog::discover(),
        }
    }
}

impl EditWorkspace {
    /// Open (or re-open) the current input path as a document tab.
    pub fn open(&mut self) {
        let path = self.input.trim();
        if path.is_empty() {
            self.error = Some(ErrorReport::from_error(
                &MpdfuError::usage(t(TextId::EDIT_NO_PREVIEW)),
                t(TextId::EDIT_JOB_LABEL),
            ));
            return;
        }
        let password = password_value(&self.password).map(str::to_owned);
        match EditSession::open(Path::new(path), password.as_deref()) {
            Ok(session) => {
                self.sessions.insert(path.to_owned(), session);
                self.active_key = path.to_owned();
                self.page = 1;
                self.selected.clear();
                self.preview = None;
                self.preview_key.clear();
                self.error = None;
                self.status = Some(t(TextId::EDIT_JOB_DONE).to_owned());
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::EDIT_JOB_LABEL)));
            }
        }
    }

    /// Activate an already-open document tab by its path key.
    pub fn activate(&mut self, key: &str) {
        if self.sessions.contains_key(key) {
            key.clone_into(&mut self.active_key);
            key.clone_into(&mut self.input);
            self.selected.clear();
            self.preview = None;
            self.preview_key.clear();
        }
    }

    /// Active session, when a document is open.
    #[must_use]
    pub fn session(&self) -> Option<&EditSession> {
        self.sessions.get(&self.active_key)
    }

    /// Mutable active session, when a document is open.
    pub fn session_mut(&mut self) -> Option<&mut EditSession> {
        self.sessions.get_mut(&self.active_key)
    }

    /// Number of open document tabs.
    #[must_use]
    pub fn tab_count(&self) -> usize {
        self.sessions.len()
    }

    fn report(&mut self, result: Result<()>) {
        match result {
            Ok(()) => self.status = Some(t(TextId::EDIT_JOB_DONE).to_owned()),
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::EDIT_JOB_LABEL)));
            }
        }
    }

    fn apply(&mut self, command: &DomainEditCommand) {
        let Some(session) = self.session_mut() else {
            self.report(Err(MpdfuError::usage(t(TextId::EDIT_NO_PREVIEW))));
            return;
        };
        match session.apply(command) {
            Ok(outcome) => {
                self.notices = outcome.notices();
                self.status = Some(t(TextId::EDIT_JOB_DONE).to_owned());
                self.error = None;
                self.preview_key.clear();
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::EDIT_JOB_LABEL)));
            }
        }
    }

    fn style(&self) -> TextStyle {
        let mut style = TextStyle::new()
            .font(FontRequest::new(self.family.clone()).style(self.style))
            .size(self.size)
            .color(self.color);
        if self.family.trim().is_empty() {
            style = TextStyle::new().size(self.size).color(self.color);
        }
        style
    }

    fn apply_text(&mut self) {
        if self.selected.len() != 1 {
            self.report(Err(MpdfuError::usage(t(TextId::EDIT_OBJECT_NONE))));
            return;
        }
        let id = self.selected[0].clone();
        self.apply(&DomainEditCommand::EditText {
            page: self.page,
            id,
            text: self.edit_text.clone(),
            style: self.style(),
        });
    }

    fn insert_text(&mut self) {
        if self.edit_text.trim().is_empty() {
            self.report(Err(MpdfuError::usage(t(TextId::EDIT_TEXT))));
            return;
        }
        let bounds = PageBox {
            x1: self.x,
            y1: self.y,
            x2: self.x + self.width,
            y2: self.y + self.height,
        };
        self.apply(&DomainEditCommand::InsertText {
            page: self.page,
            bounds,
            text: self.edit_text.clone(),
            style: self.style(),
        });
    }

    fn insert_image(&mut self) {
        let path = PathBuf::from(self.save_path.trim());
        if self.save_path.trim().is_empty() {
            self.report(Err(MpdfuError::usage(t(TextId::EDIT_IMAGE_FILE))));
            return;
        }
        let source = ImageSource::Path(path);
        let bounds = PageBox {
            x1: self.x,
            y1: self.y,
            x2: self.x + self.width,
            y2: self.y + self.height,
        };
        self.apply(&DomainEditCommand::InsertImage {
            page: self.page,
            bounds,
            image: source,
        });
    }

    fn selected_ids(&self) -> Vec<String> {
        self.selected.clone()
    }

    fn snapshot_clipboard(&self) -> Vec<ClipboardObject> {
        let Some(session) = self.session() else {
            return Vec::new();
        };
        let Ok(info) = session.page(self.page) else {
            return Vec::new();
        };
        self.selected
            .iter()
            .filter_map(|id| info.objects.iter().find(|object| object.id == *id))
            .filter(|object| object.kind == mpdfu_engine::EditableKind::Text)
            .map(|object| ClipboardObject {
                text: object.text.clone().unwrap_or_default(),
                font_family: object.font_name.clone(),
                font_size: object.font_size,
            })
            .collect()
    }

    fn cut(&mut self) {
        self.clipboard = self.snapshot_clipboard();
        self.delete();
    }

    fn copy(&mut self) {
        self.clipboard = self.snapshot_clipboard();
        self.status = Some(t(TextId::EDIT_JOB_DONE).to_owned());
    }

    fn paste(&mut self) {
        let clipboard = self.clipboard.clone();
        if clipboard.is_empty() {
            self.report(Err(MpdfuError::usage(t(TextId::EDIT_OBJECT_NONE))));
            return;
        }
        for (index, item) in clipboard.iter().enumerate() {
            if item.text.is_empty() {
                continue;
            }
            let mut style = TextStyle::new().size(item.font_size.unwrap_or(self.size));
            if let Some(family) = &item.font_family {
                style = style.font(FontRequest::new(family.clone()));
            }
            let offset = f64::from(u32::try_from(index).unwrap_or(0)) * 12.0;
            let bounds = PageBox {
                x1: self.x + offset,
                y1: self.y + offset,
                x2: self.x + offset + self.width,
                y2: self.y + offset + self.height,
            };
            self.apply(&DomainEditCommand::InsertText {
                page: self.page,
                bounds,
                text: item.text.clone(),
                style,
            });
        }
    }

    fn move_selected(&mut self) {
        let ids = self.selected_ids();
        self.apply(&DomainEditCommand::Move {
            page: self.page,
            ids,
            dx: self.dx,
            dy: self.dy,
        });
    }

    fn resize_selected(&mut self) {
        let ids = self.selected_ids();
        self.apply(&DomainEditCommand::Resize {
            page: self.page,
            ids,
            sx: self.sx,
            sy: self.sy,
        });
    }

    fn delete(&mut self) {
        let ids = self.selected_ids();
        self.apply(&DomainEditCommand::Delete {
            page: self.page,
            ids,
        });
        self.selected.clear();
    }

    fn undo(&mut self) {
        let result = self
            .session_mut()
            .ok_or_else(|| MpdfuError::usage(t(TextId::EDIT_NO_PREVIEW)));
        let result = result.and_then(EditSession::undo);
        self.report(result);
        self.preview_key.clear();
    }

    fn redo(&mut self) {
        let result = self
            .session_mut()
            .ok_or_else(|| MpdfuError::usage(t(TextId::EDIT_NO_PREVIEW)));
        let result = result.and_then(EditSession::redo);
        self.report(result);
        self.preview_key.clear();
    }

    fn geometry_pages(&self) -> PageSelection {
        match self.scope {
            GeometryScope::Selected => PageSelection::One(self.page),
            GeometryScope::All => PageSelection::All,
        }
    }

    fn apply_geometry(&mut self) {
        let media = PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: self.geom_width,
            y2: self.geom_height,
        };
        let crop = PageBox {
            x1: self.margin,
            y1: self.margin,
            x2: self.geom_width - self.margin,
            y2: self.geom_height - self.margin,
        };
        let geometry = PageGeometry {
            media_box: Some(media),
            crop_box: Some(crop),
            rotation: Some(self.rotation),
        };
        self.apply(&DomainEditCommand::SetGeometry {
            pages: self.geometry_pages(),
            geometry,
        });
    }

    fn orientation(&mut self, portrait: bool) {
        let (width, height) = if portrait {
            (
                self.geom_height.min(self.geom_width),
                self.geom_width.max(self.geom_height),
            )
        } else {
            (
                self.geom_width.max(self.geom_height),
                self.geom_height.min(self.geom_width),
            )
        };
        self.geom_width = width;
        self.geom_height = height;
    }

    fn parse_extract_pages(&self) -> Vec<u32> {
        self.extract_pages
            .split([',', ' ', ';'])
            .filter_map(|part| part.trim().parse::<u32>().ok())
            .collect()
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let key = format!(
            "{}|{}|{}|{}",
            self.active_key,
            self.page,
            self.zoom,
            self.session().map_or(0, EditSession::revision)
        );
        if key == self.preview_key && self.preview.is_some() {
            return;
        }
        self.preview_key = key;
        self.preview = None;
        let page = self.page;
        let Some(session) = self.session() else {
            return;
        };
        let Ok(info) = session.document().page_info(page) else {
            return;
        };
        let dpi = 96.0 * f64::from(self.zoom);
        let Ok(rendered) = session.document().render_page_at_dpi(page, dpi) else {
            return;
        };
        if let Some(texture) = texture_from_render(ctx, &rendered) {
            self.preview = Some((
                page,
                PreviewTexture(texture),
                info.width_points,
                info.height_points,
            ));
        }
    }

    fn thumbnail(
        &mut self,
        ctx: &egui::Context,
        page: u32,
        revision: u64,
    ) -> Option<PreviewTexture> {
        let key = (self.active_key.clone(), page);
        if let Some((cached_revision, texture)) = self.thumbnails.get(&key)
            && *cached_revision == revision
        {
            return Some(texture.clone());
        }
        let session = self.session()?;
        let rendered = session.document().render_page_at_dpi(page, 24.0).ok()?;
        let texture = texture_from_render(ctx, &rendered)?;
        let texture = PreviewTexture(texture);
        self.thumbnails.insert(key, (revision, texture.clone()));
        Some(texture)
    }

    /// Run one editing job synchronously (used by headless tests and by the
    /// job worker through a forked session).
    #[cfg(test)]
    #[allow(
        dead_code,
        clippy::implicit_clone,
        reason = "headless test helper for the job worker path"
    )]
    fn run_blocking(&mut self, kind: EditJobKind) -> Result<EditJobResult> {
        let mut session = self
            .session()
            .ok_or_else(|| MpdfuError::usage(t(TextId::EDIT_NO_PREVIEW)))?
            .fork_for_job()?;
        let mut saved = false;
        let result = match kind {
            EditJobKind::SaveAs { path, overwrite } => {
                let outcome = session.save_as(&path, overwrite)?;
                self.last_save = Some(outcome.clone());
                saved = true;
                Ok(EditJobResult {
                    message: t_args(
                        TextId::EDIT_SAVE_RESULT,
                        &[("path", &path.display().to_string())],
                    )
                    .to_owned(),
                    warnings: outcome.warnings,
                })
            }
            EditJobKind::Overwrite { confirmed } => {
                let outcome = session.save_overwrite(confirmed)?;
                self.last_save = Some(outcome.clone());
                saved = true;
                Ok(EditJobResult {
                    message: t_args(
                        TextId::EDIT_SAVE_RESULT,
                        &[("path", &outcome.path.display().to_string())],
                    )
                    .to_owned(),
                    warnings: outcome.warnings,
                })
            }
            EditJobKind::ExtractPages { pages, path } => {
                session
                    .document()
                    .extract_pages(&pages, &path, &WriteOptions::new())?;
                Ok(EditJobResult {
                    message: path.display().to_string(),
                    warnings: Vec::new(),
                })
            }
            EditJobKind::ExtractImages { dir } => {
                let paths = session.document().extract_images(&dir)?;
                Ok(EditJobResult {
                    message: t_args(
                        TextId::EDIT_EXTRACT_IMAGES_DONE,
                        &[("count", &paths.len().to_string())],
                    )
                    .to_owned(),
                    warnings: Vec::new(),
                })
            }
        };
        if saved {
            if let Some(session) = self.session_mut() {
                session.clear_dirty();
            }
        }
        result
    }

    fn start_job(&mut self, jobs: &mut JobManager, kind: EditJobKind) {
        let Some(session) = self.session() else {
            self.report(Err(MpdfuError::usage(t(TextId::EDIT_NO_PREVIEW))));
            return;
        };
        let forked = match session.fork_for_job() {
            Ok(forked) => forked,
            Err(error) => {
                self.report(Err(error));
                return;
            }
        };
        let started_revision = session.revision();
        let started_session_key = self.active_key.clone();
        self.error = None;
        self.cancelled = false;
        let shared: SharedEditOutcome = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let worker_kind = kind.clone();
        let id = jobs.spawn(t(TextId::EDIT_JOB_LABEL), move |ctx| {
            let mut observer = JobEditObserver { ctx };
            observer.progress();
            let result = run_edit_job(forked, worker_kind, &observer);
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
        self.job_kind = Some(kind);
        self.job_session_key = Some(started_session_key);
        self.job_revision = Some(started_revision);
    }

    fn request_cancel(&mut self, jobs: &mut JobManager) {
        if let Some(id) = self.job {
            jobs.request_cancel(id);
        }
    }

    fn poll_job(&mut self, jobs: &mut JobManager) {
        jobs.poll();
        let Some(id) = self.job else {
            return;
        };
        let Some(status) = jobs.get(id).map(Job::status) else {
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
        let kind = self.job_kind.take();
        let session_key = self.job_session_key.take();
        let started_revision = self.job_revision.take();
        match result {
            Some(Ok(result)) => {
                self.status = Some(result.message);
                self.notices = result.warnings;
                self.cancelled = false;
                // A successful save clears the marker on the source session
                // as well, not just on the job's detached fork.
                if matches!(
                    kind,
                    Some(EditJobKind::SaveAs { .. } | EditJobKind::Overwrite { .. })
                ) {
                    if let (Some(key), Some(revision)) = (session_key, started_revision) {
                        self.clear_dirty_if_revision_matches(&key, revision);
                    }
                }
            }
            Some(Err(error)) if error.category() == ErrorCategory::Cancelled => {
                self.cancelled = true;
            }
            Some(Err(error)) => {
                self.cancelled = false;
                self.error = Some(ErrorReport::from_error(&error, t(TextId::EDIT_JOB_LABEL)));
            }
            None => {}
        }
    }

    fn clear_dirty_if_revision_matches(&mut self, session_key: &str, revision: u64) {
        if let Some(session) = self.sessions.get_mut(session_key)
            && session.revision() == revision
        {
            session.clear_dirty();
        }
    }
}

#[allow(
    clippy::implicit_clone,
    reason = "localised result strings are owned once"
)]
fn run_edit_job(
    mut session: EditSession,
    kind: EditJobKind,
    observer: &JobEditObserver,
) -> Result<EditJobResult> {
    observer.check_cancelled()?;
    match kind {
        EditJobKind::SaveAs { path, overwrite } => {
            let warnings = save_edit_job(&mut session, &path, overwrite, observer)?;
            Ok(EditJobResult {
                message: t_args(
                    TextId::EDIT_SAVE_RESULT,
                    &[("path", &path.display().to_string())],
                )
                .to_owned(),
                warnings,
            })
        }
        EditJobKind::Overwrite { confirmed } => {
            if !confirmed {
                session.save_overwrite(false)?;
            }
            let path = session.source().to_path_buf();
            let warnings = save_edit_job(&mut session, &path, true, observer)?;
            Ok(EditJobResult {
                message: t_args(
                    TextId::EDIT_SAVE_RESULT,
                    &[("path", &path.display().to_string())],
                )
                .to_owned(),
                warnings,
            })
        }
        EditJobKind::ExtractPages { pages, path } => {
            let (mut extracted, mut summary) = session
                .document()
                .extract_to_document_with_check(&pages, || observer.check_cancelled())?;
            observer.check_cancelled()?;
            let save_summary = extracted
                .save_as_with_check(&path, &WriteOptions::new(), || observer.check_cancelled())?;
            summary.warnings.extend(save_summary.warnings);
            Ok(EditJobResult {
                message: path.display().to_string(),
                warnings: summary.warnings,
            })
        }
        EditJobKind::ExtractImages { dir } => {
            let paths = extract_images_for_job(&session, &dir, observer)?;
            Ok(EditJobResult {
                message: t_args(
                    TextId::EDIT_EXTRACT_IMAGES_DONE,
                    &[("count", &paths.len().to_string())],
                )
                .to_owned(),
                warnings: Vec::new(),
            })
        }
    }
}

fn save_edit_job(
    session: &mut EditSession,
    target: &Path,
    overwrite: bool,
    observer: &JobEditObserver,
) -> Result<Vec<String>> {
    observer.check_cancelled()?;
    let options = if overwrite {
        WriteOptions::new().overwrite()
    } else {
        WriteOptions::new()
    };
    let outcome =
        session.save_as_with_options_and_check(target, &options, || observer.check_cancelled())?;
    Ok(outcome.warnings)
}

static NEXT_EDIT_EXTRACT_STAGE: AtomicU64 = AtomicU64::new(0);

fn extract_images_for_job(
    session: &EditSession,
    dir: &Path,
    observer: &JobEditObserver,
) -> Result<Vec<PathBuf>> {
    let images = session
        .document()
        .embedded_images_with_check(|| observer.check_cancelled())?;
    observer.check_cancelled()?;
    let stage = loop {
        let sequence = NEXT_EDIT_EXTRACT_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            ".mpdfu-edit-extract-{}-{sequence}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => break path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(MpdfuError::input_io(&path, &error)),
        }
    };

    let result = (|| {
        let mut staged = Vec::with_capacity(images.len());
        for image in images {
            observer.check_cancelled()?;
            let resource_name = image
                .resource_name
                .chars()
                .map(|ch| {
                    if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                        ch
                    } else {
                        '_'
                    }
                })
                .collect::<String>();
            let file_name = format!(
                "page{}-{resource_name}.{}",
                image.page,
                image.format.extension()
            );
            let staged_path = stage.join(&file_name);
            write_atomic_with(&staged_path, &image.bytes, &WriteOptions::new())?;
            staged.push((staged_path, dir.join(file_name)));
        }
        // No destination file is touched until all extracted data is staged
        // and cancellation has been checked immediately before commit.
        observer.check_cancelled()?;
        let mut paths = Vec::with_capacity(staged.len());
        for (staged_path, output_path) in staged {
            let bytes = std::fs::read(&staged_path)
                .map_err(|error| MpdfuError::input_io(&staged_path, &error))?;
            write_atomic_with(&output_path, &bytes, &WriteOptions::new().overwrite())?;
            paths.push(output_path);
        }
        Ok(paths)
    })();

    let cleanup = std::fs::remove_dir_all(&stage);
    if let Err(error) = cleanup
        && result.is_ok()
    {
        return Err(MpdfuError::input_io(&stage, &error));
    }
    result
}

fn non_empty_path(text: &str) -> Option<PathBuf> {
    if text.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(text.trim()))
    }
}

/// The editing screen, hosting the visual compare workspace.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools, reason = "flags")]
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
    // ---- Compress workspace ----
    compress_form: CompressForm,
    compress_job: Option<JobId>,
    compress_shared: Option<SharedCompressOutcome>,
    compress_outcome: Option<CompressOutcome>,
    compress_error: Option<ErrorReport>,
    compress_cancelled: bool,
    compress_preview: Option<CompressionPreview>,
    compress_preview_key: String,
    compress_texture: Option<PreviewTexture>,
    // ---- Redact workspace ----
    redact_form: RedactForm,
    redact_job: Option<JobId>,
    redact_shared: Option<SharedRedactOutcome>,
    redact_outcome: Option<RedactOutcome>,
    redact_error: Option<ErrorReport>,
    redact_cancelled: bool,
    redact_preview: Option<(u32, PreviewTexture, f64, f64)>,
    redact_preview_key: String,
    // ---- Annotate workspace ----
    annotate: AnnotateWorkspace,
    // ---- In-place Edit workspace ----
    edit: EditWorkspace,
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
            compress_form: CompressForm::default(),
            compress_job: None,
            compress_shared: None,
            compress_outcome: None,
            compress_error: None,
            compress_cancelled: false,
            compress_preview: None,
            compress_preview_key: String::new(),
            compress_texture: None,
            redact_form: RedactForm::default(),
            redact_job: None,
            redact_shared: None,
            redact_outcome: None,
            redact_error: None,
            redact_cancelled: false,
            redact_preview: None,
            redact_preview_key: String::new(),
            annotate: AnnotateWorkspace::default(),
            edit: EditWorkspace::default(),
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

    // ---- compress job plumbing ------------------------------------------

    fn poll_compress_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.compress_job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(Job::status) else {
            return;
        };
        if !status.is_terminal() {
            return;
        }
        let result = self
            .compress_shared
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.compress_job = None;
        match result {
            Some(Ok(outcome)) => {
                self.compress_outcome = Some(outcome);
                self.compress_error = None;
                self.compress_cancelled = false;
            }
            Some(Err(error)) if error.category() == ErrorCategory::Cancelled => {
                self.compress_cancelled = true;
                self.compress_error = None;
            }
            Some(Err(error)) => {
                self.compress_cancelled = false;
                self.compress_error = Some(ErrorReport::from_error(
                    &error,
                    t(TextId::COMPRESS_JOB_LABEL),
                ));
            }
            None => {}
        }
    }

    fn start_compress(&mut self) {
        let job = match self.compress_form.job() {
            Ok(job) => job,
            Err(error) => {
                self.compress_error = Some(ErrorReport::from_error(
                    &error,
                    t(TextId::COMPRESS_JOB_LABEL),
                ));
                return;
            }
        };
        let context = self.compress_form.context();
        self.compress_outcome = None;
        self.compress_error = None;
        self.compress_cancelled = false;
        let shared: SharedCompressOutcome = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let id = self.jobs.spawn(t(TextId::COMPRESS_JOB_LABEL), move |ctx| {
            let mut observer = JobCompressObserver { ctx };
            let result = execute_compress(&job, &context, &mut observer);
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
        self.compress_shared = Some(shared);
        self.compress_job = Some(id);
    }

    fn request_compress_cancel(&mut self) {
        if let Some(id) = self.compress_job {
            self.jobs.request_cancel(id);
        }
    }

    /// Recompute the projected size and page preview from the actual
    /// operation. Callers pass an `egui::Context` so the texture can be
    /// created headlessly in tests as well as in a live window.
    pub fn refresh_compress_preview(&mut self, ctx: &egui::Context) {
        let key = self.compress_form.preview_key();
        if key == self.compress_preview_key && self.compress_preview.is_some() {
            return;
        }
        self.compress_preview_key = key;
        self.compress_preview = None;
        self.compress_texture = None;
        if self.compress_form.input.trim().is_empty() {
            return;
        }
        let Ok(job) = self.compress_form.job() else {
            return;
        };
        let password = password_value(&self.compress_form.password).map(str::to_owned);
        let Ok(document) = mpdfu_engine::Document::open(
            Path::new(self.compress_form.input.trim()),
            password.as_deref(),
        ) else {
            return;
        };
        let Ok(preview) = mpdfu_engine::compression_preview(&document, &job.profile, 1) else {
            return;
        };
        self.compress_texture = texture_from_render(ctx, &preview.page).map(PreviewTexture);
        self.compress_preview = Some(preview);
    }

    // ---- redact job plumbing --------------------------------------------

    fn poll_redact_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.redact_job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(Job::status) else {
            return;
        };
        if !status.is_terminal() {
            return;
        }
        let result = self
            .redact_shared
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.redact_job = None;
        match result {
            Some(Ok(outcome)) => {
                self.redact_outcome = Some(outcome);
                self.redact_error = None;
                self.redact_cancelled = false;
            }
            Some(Err(error)) if error.category() == ErrorCategory::Cancelled => {
                self.redact_cancelled = true;
                self.redact_error = None;
            }
            Some(Err(error)) => {
                self.redact_cancelled = false;
                self.redact_error =
                    Some(ErrorReport::from_error(&error, t(TextId::REDACT_JOB_LABEL)));
            }
            None => {}
        }
    }

    fn start_redact(&mut self) {
        let job = self.redact_form.job();
        let context = self.redact_form.context();
        if let Err(error) = job.validate(&context) {
            self.redact_error = Some(ErrorReport::from_error(&error, t(TextId::REDACT_JOB_LABEL)));
            return;
        }
        self.redact_outcome = None;
        self.redact_error = None;
        self.redact_cancelled = false;
        let shared: SharedRedactOutcome = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let id = self.jobs.spawn(t(TextId::REDACT_JOB_LABEL), move |ctx| {
            let mut observer = JobRedactObserver { ctx };
            let result = execute_redact(&job, &context, &mut observer);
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
        self.redact_shared = Some(shared);
        self.redact_job = Some(id);
    }

    fn request_redact_cancel(&mut self) {
        if let Some(id) = self.redact_job {
            self.jobs.request_cancel(id);
        }
    }

    /// Render the selected page for the redaction preview.
    pub fn refresh_redact_preview(&mut self, ctx: &egui::Context) {
        let key = self.redact_form.preview_key();
        if key == self.redact_preview_key && self.redact_preview.is_some() {
            return;
        }
        self.redact_preview_key = key;
        self.redact_preview = None;
        if self.redact_form.input.trim().is_empty() || self.redact_form.page == 0 {
            return;
        }
        let password = password_value(&self.redact_form.password).map(str::to_owned);
        let Ok(document) = mpdfu_engine::Document::open(
            Path::new(self.redact_form.input.trim()),
            password.as_deref(),
        ) else {
            return;
        };
        let page = self.redact_form.page;
        let Ok(info) = document.page_info(page) else {
            return;
        };
        let Ok(rendered) = document.render_page_at_dpi(page, 120.0) else {
            return;
        };
        if let Some(texture) = texture_from_render(ctx, &rendered) {
            self.redact_preview = Some((
                page,
                PreviewTexture(texture),
                info.width_points,
                info.height_points,
            ));
        }
    }

    // ---- rendering ------------------------------------------------------

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::COMPARE_INPUTS));
        egui::Grid::new("compare_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::COMPARE_LEFT_FILE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.left_path)
                        .hint_text(t(TextId::COMPARE_PATH_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_LEFT_FILE));
                ui.end_row();
                ui.label(t(TextId::COMPARE_LEFT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.left_password)
                        .password(true)
                        .hint_text(t(TextId::COMPARE_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_LEFT_PASSWORD));
                ui.end_row();
                ui.label(t(TextId::COMPARE_RIGHT_FILE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.right_path)
                        .hint_text(t(TextId::COMPARE_PATH_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_RIGHT_FILE));
                ui.end_row();
                ui.label(t(TextId::COMPARE_RIGHT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.right_password)
                        .password(true)
                        .hint_text(t(TextId::COMPARE_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_RIGHT_PASSWORD));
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
            let response = ui.add(
                egui::Slider::new(&mut self.overlay_opacity, 0.0..=1.0)
                    .text(t(TextId::COMPARE_OVERLAY_OPACITY)),
            );
            crate::a11y::name_spin(&response, t(TextId::COMPARE_OVERLAY_OPACITY));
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
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.export_path)
                    .hint_text(t(TextId::COMPARE_EXPORT_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::COMPARE_EXPORT));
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

    fn render_edit_help(ui: &mut egui::Ui) {
        ui.separator();
        ui.collapsing(t(TextId::EDIT_HELP_TITLE), |ui| {
            ui.label(t(TextId::EDIT_HELP_BODY));
            for id in [
                TextId::EDIT_LIMIT_NO_REFLOW,
                TextId::EDIT_LIMIT_NO_INHERIT,
                TextId::EDIT_LIMIT_FONTS,
                TextId::EDIT_LIMIT_VECTORS,
                TextId::EDIT_LIMIT_ENCODING,
                TextId::EDIT_SHORTCUTS,
            ] {
                ui.label(format!("\u{2022} {}", t(id)));
            }
        });
    }

    #[allow(
        clippy::too_many_lines,
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        reason = "editor layout and preview overlay pixel coordinates are bounded by the render size"
    )]
    fn render_edit(&mut self, ui: &mut egui::Ui) {
        ui.label(t(TextId::EDIT_SUBTITLE));
        ui.separator();

        // Document tab bar. Each tab owns its own session and undo history.
        let tabs: Vec<String> = self.edit.sessions.keys().cloned().collect();
        if !tabs.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for key in &tabs {
                    if ui
                        .selectable_label(self.edit.active_key == *key, file_name(key))
                        .clicked()
                    {
                        self.edit.activate(key);
                    }
                }
            });
        }

        ui.heading(t(TextId::EDIT_INPUTS));
        egui::Grid::new("edit_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::COMPARE_LEFT_FILE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.edit.input)
                        .hint_text(t(TextId::COMPARE_PATH_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_LEFT_FILE));
                ui.end_row();
                ui.label(t(TextId::EDIT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.edit.password)
                        .password(true)
                        .hint_text(t(TextId::COMPARE_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::EDIT_PASSWORD));
                ui.end_row();
            });
        if ui.button(t(TextId::EDIT_OPEN)).clicked() {
            self.edit.open();
        }

        // Keyboard undo/redo with toolbar-equivalent behaviour.
        let (undo_key, redo_key) = ui.input(|input| {
            let command = input.modifiers.ctrl || input.modifiers.command;
            (
                command && input.key_pressed(egui::Key::Z) && !input.modifiers.shift,
                (command && input.key_pressed(egui::Key::Z) && input.modifiers.shift)
                    || (command && input.key_pressed(egui::Key::Y)),
            )
        });
        if undo_key {
            self.edit.undo();
        }
        if redo_key {
            self.edit.redo();
        }

        let page_count = self.edit.session().map_or(1, EditSession::page_count);
        let page = self.edit.page.clamp(1, page_count);
        self.edit.page = page;
        let Some(session) = self.edit.session() else {
            if let Some(error) = &self.edit.error {
                ui.label(egui::RichText::new(t(error.title)).strong());
                ui.label(&error.cause);
            }
            ui.label(t(TextId::EDIT_NO_PREVIEW));
            Self::render_edit_help(ui);
            return;
        };
        let page_info = session.page(page);
        let objects: Vec<mpdfu_engine::EditableObject> = page_info
            .as_ref()
            .map(|info| info.objects.clone())
            .unwrap_or_default();
        let non_editable = page_info.ok().and_then(|info| info.non_editable);
        let dirty = session.is_dirty();
        let undo_depth = session.undo_depth();
        let redo_depth = session.redo_depth();

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::EDIT_PAGE_PREV)).clicked() {
                self.edit.page = page.saturating_sub(1).max(1);
                self.edit.preview_key.clear();
            }
            ui.label(t_args(
                TextId::EDIT_PAGE,
                &[
                    ("page", &page.to_string()),
                    ("total", &page_count.to_string()),
                ],
            ));
            if ui.button(t(TextId::EDIT_PAGE_NEXT)).clicked() {
                self.edit.page = (page + 1).min(page_count);
                self.edit.preview_key.clear();
            }
            ui.separator();
            if ui.button(t(TextId::EDIT_ZOOM_OUT)).clicked() {
                self.edit.zoom = (self.edit.zoom - ZOOM_STEP).clamp(MIN_ZOOM, MAX_ZOOM);
                self.edit.preview_key.clear();
            }
            ui.label(t_args(
                TextId::EDIT_ZOOM,
                &[("percent", &format!("{:.0}", self.edit.zoom * 100.0))],
            ));
            if ui.button(t(TextId::EDIT_ZOOM_IN)).clicked() {
                self.edit.zoom = (self.edit.zoom + ZOOM_STEP).clamp(MIN_ZOOM, MAX_ZOOM);
                self.edit.preview_key.clear();
            }
        });
        let revision = self.edit.session().map_or(0, EditSession::revision);
        name_widget(
            ui.label(egui::RichText::new(t(TextId::A11Y_EDIT_PAGE_LIST)).weak()),
            egui::WidgetType::Label,
            t(TextId::A11Y_EDIT_PAGE_LIST).to_owned(),
        );
        egui::ScrollArea::horizontal()
            .id_salt("edit_page_navigation")
            .max_height(108.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for thumbnail_page in 1..=page_count {
                        let label = t_args(
                            TextId::EDIT_PAGE,
                            &[
                                ("page", &thumbnail_page.to_string()),
                                ("total", &page_count.to_string()),
                            ],
                        );
                        ui.allocate_ui_with_layout(
                            egui::vec2(76.0, 94.0),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                if ui.is_rect_visible(ui.max_rect())
                                    && let Some(texture) =
                                        self.edit.thumbnail(ui.ctx(), thumbnail_page, revision)
                                {
                                    ui.add(egui::Image::new((
                                        texture.0.id(),
                                        egui::vec2(56.0, 68.0),
                                    )));
                                }
                                let response = ui
                                    .selectable_label(
                                        self.edit.page == thumbnail_page,
                                        thumbnail_page.to_string(),
                                    )
                                    .on_hover_text(label.clone());
                                response.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        true,
                                        label.clone(),
                                    )
                                });
                                if response.clicked() {
                                    self.edit.page = thumbnail_page;
                                    self.edit.selected.clear();
                                    self.edit.preview_key.clear();
                                }
                            },
                        );
                    }
                });
            });

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::EDIT_UNDO)).clicked() {
                self.edit.undo();
            }
            if ui.button(t(TextId::EDIT_REDO)).clicked() {
                self.edit.redo();
            }
            ui.label(t_args(
                TextId::EDIT_HISTORY,
                &[
                    ("undo", &undo_depth.to_string()),
                    ("redo", &redo_depth.to_string()),
                ],
            ));
            if dirty {
                ui.label(egui::RichText::new(t(TextId::COMMON_MODIFIED)).weak());
            }
        });

        // Page preview: edits are already applied in the working session, so
        // this is the real document render, not an overlay that vanishes.
        self.edit.refresh_preview(ui.ctx());
        ui.heading(t(TextId::EDIT_PREVIEW));
        if let Some((preview_page, texture, width_points, height_points)) =
            self.edit.preview.clone()
        {
            if preview_page == page {
                let size =
                    texture.0.size_vec2() * (self.edit.zoom / self.edit.zoom.max(f32::EPSILON));
                let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Image,
                        true,
                        t(TextId::A11Y_EDIT_CANVAS),
                    )
                });
                let painter = ui.painter_at(rect);
                painter.image(
                    texture.0.id(),
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
                if width_points > 0.0 && height_points > 0.0 {
                    let selected_ids = self.edit.selected.clone();
                    for id in &selected_ids {
                        if let Some(object) = objects.iter().find(|object| object.id == *id) {
                            let scale_x = rect.width() / width_points as f32;
                            let scale_y = rect.height() / height_points as f32;
                            let bounds = egui::Rect::from_min_max(
                                rect.min
                                    + egui::vec2(
                                        object.bounds.x1 as f32 * scale_x,
                                        (height_points - object.bounds.y2) as f32 * scale_y,
                                    ),
                                rect.min
                                    + egui::vec2(
                                        object.bounds.x2 as f32 * scale_x,
                                        (height_points - object.bounds.y1) as f32 * scale_y,
                                    ),
                            );
                            painter.rect_stroke(
                                bounds,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(2.0, ui.visuals().selection.bg_fill),
                                egui::StrokeKind::Outside,
                            );
                            let handle = egui::Rect::from_center_size(
                                bounds.right_bottom(),
                                egui::vec2(12.0, 12.0),
                            );
                            painter.rect_filled(
                                handle,
                                egui::CornerRadius::ZERO,
                                ui.visuals().selection.bg_fill,
                            );
                            let handle_response = ui.interact(
                                handle,
                                ui.make_persistent_id(("edit-resize-handle", &object.id)),
                                egui::Sense::drag(),
                            );
                            handle_response.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    true,
                                    t(TextId::A11Y_EDIT_RESIZE_HANDLE),
                                )
                            });
                            if handle_response.drag_started()
                                && let Some(position) = handle_response.interact_pointer_pos()
                            {
                                self.edit.resize_drag = Some((
                                    object.id.clone(),
                                    position,
                                    object.bounds.width(),
                                    object.bounds.height(),
                                ));
                            }
                            if handle_response.drag_stopped()
                                && let Some((id, start, width, height)) =
                                    self.edit.resize_drag.take()
                            {
                                let current =
                                    handle_response.interact_pointer_pos().unwrap_or(start);
                                let delta = current - start;
                                let scale_x = rect.width() / width_points as f32;
                                let scale_y = rect.height() / height_points as f32;
                                if width > 0.0 && height > 0.0 {
                                    self.edit.selected = vec![id];
                                    self.edit.sx = (1.0 + f64::from(delta.x / scale_x) / width)
                                        .clamp(0.05, 20.0);
                                    self.edit.sy = (1.0 - f64::from(delta.y / scale_y) / height)
                                        .clamp(0.05, 20.0);
                                    self.edit.resize_selected();
                                }
                            }
                        }
                    }
                }
                if let Some(position) = response.interact_pointer_pos() {
                    if response.clicked() && width_points > 0.0 && height_points > 0.0 {
                        let px = (position.x - rect.min.x) / rect.width() * width_points as f32;
                        let py = (rect.max.y - position.y) / rect.height() * height_points as f32;
                        let hit = objects.iter().find(|object| {
                            px as f64 >= object.bounds.x1
                                && px as f64 <= object.bounds.x2
                                && py as f64 >= object.bounds.y1
                                && py as f64 <= object.bounds.y2
                        });
                        if let Some(object) = hit {
                            self.edit.selected = vec![object.id.clone()];
                        }
                    }
                }
            }
        } else {
            ui.label(t(TextId::EDIT_NO_PREVIEW));
        }
        if ui.button(t(TextId::EDIT_REFRESH_PREVIEW)).clicked() {
            self.edit.preview_key.clear();
            self.edit.refresh_preview(ui.ctx());
        }

        if let Some(reason) = non_editable {
            let message = match reason {
                mpdfu_engine::NonEditableReason::ImageOnly => TextId::EDIT_SCAN_MESSAGE,
                mpdfu_engine::NonEditableReason::OutlinedText => TextId::EDIT_OUTLINE_MESSAGE,
            };
            ui.label(egui::RichText::new(t(message)).color(ui.visuals().warn_fg_color));
        }

        ui.separator();
        ui.heading(t(TextId::EDIT_OBJECTS));
        name_widget(
            ui.label(egui::RichText::new(t(TextId::A11Y_EDIT_OBJECT_LIST)).weak()),
            egui::WidgetType::Label,
            t(TextId::A11Y_EDIT_OBJECT_LIST).to_owned(),
        );
        if objects.is_empty() {
            ui.label(t(TextId::EDIT_OBJECT_NONE));
        } else {
            egui::ScrollArea::vertical()
                .id_salt("edit_object_list")
                .max_height(200.0)
                .show(ui, |ui| {
                    for object in &objects {
                        let label = t_args(
                            TextId::EDIT_OBJECT_ENTRY,
                            &[
                                ("id", &object.id),
                                ("kind", object.kind.as_str()),
                                ("text", object.text.as_deref().unwrap_or("")),
                            ],
                        );
                        let selected = self.edit.selected.contains(&object.id);
                        if ui.selectable_label(selected, label).clicked() {
                            if selected {
                                self.edit.selected.retain(|id| id != &object.id);
                            } else {
                                self.edit.selected.push(object.id.clone());
                            }
                        }
                        if let Some(issue) = &object.editability_issue {
                            ui.label(egui::RichText::new(issue).color(ui.visuals().warn_fg_color));
                        }
                    }
                });
        }
        if ui.button(t(TextId::EDIT_CLEAR_SELECTION)).clicked() {
            self.edit.selected.clear();
        }

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::EDIT_TOOL));
            for (tool, label) in [
                (EditTool::Text, TextId::EDIT_TOOL_TEXT),
                (EditTool::InsertText, TextId::EDIT_TOOL_INSERT_TEXT),
                (EditTool::InsertImage, TextId::EDIT_TOOL_INSERT_IMAGE),
                (EditTool::Select, TextId::EDIT_TOOL_SELECT),
            ] {
                ui.selectable_value(&mut self.edit.tool, tool, t(label));
            }
        });

        ui.horizontal(|ui| {
            ui.label(t(TextId::EDIT_TEXT));
            name_widget(
                ui.text_edit_singleline(&mut self.edit.edit_text),
                egui::WidgetType::TextEdit,
                t(TextId::A11Y_EDIT_TEXT_FIELD).to_owned(),
            );
        });
        egui::Grid::new("edit_properties")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::EDIT_FONT_FAMILY));
                ui.horizontal(|ui| {
                    name_widget(
                        ui.text_edit_singleline(&mut self.edit.family),
                        egui::WidgetType::TextEdit,
                        t(TextId::A11Y_EDIT_FONT_FAMILY_INPUT).to_owned(),
                    );
                    let response = egui::ComboBox::from_id_salt("edit_font_family")
                        .selected_text(self.edit.family.clone())
                        .show_ui(ui, |ui| {
                            let mut families = vec![
                                "Helvetica".to_owned(),
                                "Times".to_owned(),
                                "Courier".to_owned(),
                            ];
                            families.extend(self.edit.font_catalog.families());
                            families.sort();
                            families.dedup();
                            for family in families {
                                ui.selectable_value(&mut self.edit.family, family.clone(), family);
                            }
                        });
                    name_widget(
                        response.response,
                        egui::WidgetType::ComboBox,
                        t(TextId::A11Y_EDIT_FONT_FAMILY_PICKER).to_owned(),
                    );
                });
                ui.end_row();
                ui.label(t(TextId::EDIT_FONT_STYLE));
                let response = egui::ComboBox::from_id_salt("edit_font_style")
                    .selected_text(t(match self.edit.style {
                        FontStyle::Regular => TextId::EDIT_STYLE_REGULAR,
                        FontStyle::Bold => TextId::EDIT_STYLE_BOLD,
                        FontStyle::Italic => TextId::EDIT_STYLE_ITALIC,
                        FontStyle::BoldItalic => TextId::EDIT_STYLE_BOLD_ITALIC,
                    }))
                    .show_ui(ui, |ui| {
                        for (style, label) in [
                            (FontStyle::Regular, TextId::EDIT_STYLE_REGULAR),
                            (FontStyle::Bold, TextId::EDIT_STYLE_BOLD),
                            (FontStyle::Italic, TextId::EDIT_STYLE_ITALIC),
                            (FontStyle::BoldItalic, TextId::EDIT_STYLE_BOLD_ITALIC),
                        ] {
                            ui.selectable_value(&mut self.edit.style, style, t(label));
                        }
                    });
                name_widget(
                    response.response,
                    egui::WidgetType::ComboBox,
                    t(TextId::EDIT_FONT_STYLE).to_owned(),
                );
                ui.end_row();
                ui.label(t(TextId::EDIT_FONT_SIZE));
                name_widget(
                    ui.add(egui::DragValue::new(&mut self.edit.size).range(1.0..=1000.0)),
                    egui::WidgetType::DragValue,
                    t(TextId::EDIT_FONT_SIZE).to_owned(),
                );
                ui.end_row();
                for (label, value) in [
                    (TextId::EDIT_POSITION_X, &mut self.edit.x),
                    (TextId::EDIT_POSITION_Y, &mut self.edit.y),
                    (TextId::EDIT_SIZE_W, &mut self.edit.width),
                    (TextId::EDIT_SIZE_H, &mut self.edit.height),
                    (TextId::EDIT_MOVE_DX, &mut self.edit.dx),
                    (TextId::EDIT_MOVE_DY, &mut self.edit.dy),
                    (TextId::EDIT_RESIZE_SX, &mut self.edit.sx),
                    (TextId::EDIT_RESIZE_SY, &mut self.edit.sy),
                ] {
                    ui.label(t(label));
                    name_widget(
                        ui.add(egui::DragValue::new(value).speed(0.5)),
                        egui::WidgetType::DragValue,
                        t(label).to_owned(),
                    );
                    ui.end_row();
                }
            });
        color_row(ui, "edit_color", &mut self.edit.color);
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::EDIT_APPLY_TEXT)).clicked() {
                self.edit.apply_text();
            }
            if ui.button(t(TextId::EDIT_INSERT_TEXT)).clicked() {
                self.edit.insert_text();
            }
            if ui.button(t(TextId::EDIT_INSERT_IMAGE)).clicked() {
                self.edit.insert_image();
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::EDIT_IMAGE_FILE));
            let response = ui.text_edit_singleline(&mut self.edit.save_path);
            crate::a11y::name_text(&response, t(TextId::EDIT_IMAGE_FILE));
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::EDIT_CUT)).clicked() {
                self.edit.cut();
            }
            if ui.button(t(TextId::EDIT_COPY)).clicked() {
                self.edit.copy();
            }
            if ui.button(t(TextId::EDIT_PASTE)).clicked() {
                self.edit.paste();
            }
            if ui.button(t(TextId::EDIT_MOVE)).clicked() {
                self.edit.move_selected();
            }
            if ui.button(t(TextId::EDIT_RESIZE)).clicked() {
                self.edit.resize_selected();
            }
            if ui.button(t(TextId::EDIT_DELETE)).clicked() {
                self.edit.delete();
            }
        });

        ui.separator();
        ui.heading(t(TextId::EDIT_GEOMETRY));
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::EDIT_SCOPE));
            ui.selectable_value(
                &mut self.edit.scope,
                GeometryScope::Selected,
                t(TextId::EDIT_SCOPE_SELECTED),
            );
            ui.selectable_value(
                &mut self.edit.scope,
                GeometryScope::All,
                t(TextId::EDIT_SCOPE_ALL),
            );
        });
        egui::Grid::new("edit_geometry")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::EDIT_GEOMETRY_WIDTH));
                name_widget(
                    ui.add(egui::DragValue::new(&mut self.edit.geom_width).range(1.0..=14400.0)),
                    egui::WidgetType::DragValue,
                    t(TextId::EDIT_GEOMETRY_WIDTH).to_owned(),
                );
                ui.end_row();
                ui.label(t(TextId::EDIT_GEOMETRY_HEIGHT));
                name_widget(
                    ui.add(egui::DragValue::new(&mut self.edit.geom_height).range(1.0..=14400.0)),
                    egui::WidgetType::DragValue,
                    t(TextId::EDIT_GEOMETRY_HEIGHT).to_owned(),
                );
                ui.end_row();
                ui.label(t(TextId::EDIT_MARGIN));
                name_widget(
                    ui.add(egui::DragValue::new(&mut self.edit.margin).range(0.0..=1000.0)),
                    egui::WidgetType::DragValue,
                    t(TextId::EDIT_MARGIN).to_owned(),
                );
                ui.end_row();
                ui.label(t(TextId::EDIT_ROTATION));
                name_widget(
                    ui.add(egui::DragValue::new(&mut self.edit.rotation).range(0..=359)),
                    egui::WidgetType::DragValue,
                    t(TextId::EDIT_ROTATION).to_owned(),
                );
                ui.end_row();
            });
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::EDIT_ORIENT_PORTRAIT)).clicked() {
                self.edit.orientation(true);
            }
            if ui.button(t(TextId::EDIT_ORIENT_LANDSCAPE)).clicked() {
                self.edit.orientation(false);
            }
            if ui.button(t(TextId::EDIT_APPLY_GEOMETRY)).clicked() {
                self.edit.apply_geometry();
            }
        });

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::EDIT_EXTRACT_PAGE_LIST));
            let response = ui.text_edit_singleline(&mut self.edit.extract_pages);
            crate::a11y::name_text(&response, t(TextId::EDIT_EXTRACT_PAGE_LIST));
            if ui.button(t(TextId::EDIT_EXTRACT_PAGES)).clicked() {
                let pages = self.edit.parse_extract_pages();
                let target = PathBuf::from(self.edit.save_path.trim());
                if pages.is_empty() || target.as_os_str().is_empty() {
                    self.edit
                        .report(Err(MpdfuError::usage(t(TextId::EDIT_EXTRACT_PAGE_LIST))));
                } else {
                    self.edit.start_job(
                        &mut self.jobs,
                        EditJobKind::ExtractPages {
                            pages,
                            path: target,
                        },
                    );
                }
            }
            if ui.button(t(TextId::EDIT_EXTRACT_IMAGES)).clicked() {
                let dir = PathBuf::from(self.edit.save_path.trim());
                if dir.as_os_str().is_empty() {
                    self.edit
                        .report(Err(MpdfuError::usage(t(TextId::EDIT_SAVE_PATH))));
                } else {
                    self.edit
                        .start_job(&mut self.jobs, EditJobKind::ExtractImages { dir });
                }
            }
        });

        ui.separator();
        ui.horizontal(|ui| {
            ui.label(t(TextId::EDIT_SAVE_PATH));
            let response = ui.text_edit_singleline(&mut self.edit.save_path);
            crate::a11y::name_text(&response, t(TextId::EDIT_SAVE_PATH));
        });
        ui.checkbox(
            &mut self.edit.overwrite_confirmed,
            t(TextId::EDIT_SAVE_CONFIRM),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::EDIT_SAVE_AS)).clicked() {
                let path = PathBuf::from(self.edit.save_path.trim());
                if path.as_os_str().is_empty() {
                    self.edit
                        .report(Err(MpdfuError::usage(t(TextId::EDIT_SAVE_PATH))));
                } else {
                    let overwrite = self.edit.overwrite_confirmed;
                    self.edit
                        .start_job(&mut self.jobs, EditJobKind::SaveAs { path, overwrite });
                }
            }
            if ui.button(t(TextId::EDIT_SAVE_OVERWRITE)).clicked() {
                let confirmed = self.edit.overwrite_confirmed;
                self.edit
                    .start_job(&mut self.jobs, EditJobKind::Overwrite { confirmed });
            }
        });
        Self::render_job_progress(
            ui,
            self.edit.job.and_then(|id| self.jobs.get(id)),
            TextId::EDIT_JOB_IDLE,
        );
        if ui
            .add_enabled(
                self.edit.job.is_some(),
                egui::Button::new(t(TextId::COMMON_CANCEL)),
            )
            .clicked()
        {
            self.edit.request_cancel(&mut self.jobs);
        }
        if self.edit.cancelled {
            ui.label(t(TextId::EDIT_JOB_CANCELLED));
        }
        if let Some(status) = &self.edit.status {
            ui.label(status);
        }
        if let Some(error) = &self.edit.error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
        }

        ui.separator();
        ui.heading(t(TextId::EDIT_NOTICES));
        if self.edit.notices.is_empty() {
            ui.label(t(TextId::EDIT_NO_NOTICES));
        } else {
            for notice in &self.edit.notices {
                ui.label(notice);
            }
        }
        if let Some(saved) = &self.edit.last_save {
            if !saved.warnings.is_empty() {
                ui.label(t(TextId::EDIT_WARNINGS));
                for warning in &saved.warnings {
                    ui.label(warning);
                }
            }
        }
        Self::render_edit_help(ui);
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

fn position_combo(ui: &mut egui::Ui, id: &str, value: &mut TextPreset, name: &str) {
    let response = egui::ComboBox::from_id_salt(id)
        .selected_text(position_label(*value))
        .show_ui(ui, |ui| {
            for preset in POSITIONS {
                ui.selectable_value(value, preset, position_label(preset));
            }
        });
    crate::a11y::name_combo(&response.response, name);
}

fn font_combo(ui: &mut egui::Ui, id: &str, value: &mut StandardFont, name: &str) {
    let response = egui::ComboBox::from_id_salt(id)
        .selected_text(font_label(*value))
        .show_ui(ui, |ui| {
            for font in mpdfu_editing::insert::ops::FONT_CHOICES {
                ui.selectable_value(value, *font, font_label(*font));
            }
        });
    crate::a11y::name_combo(&response.response, name);
}

fn highlight_combo(ui: &mut egui::Ui, id: &str, value: &mut LinkHighlight, name: &str) {
    let response = egui::ComboBox::from_id_salt(id)
        .selected_text(highlight_label(*value))
        .show_ui(ui, |ui| {
            for highlight in mpdfu_editing::insert::ops::HIGHLIGHT_CHOICES {
                ui.selectable_value(value, *highlight, highlight_label(*highlight));
            }
        });
    crate::a11y::name_combo(&response.response, name);
}

fn alignment_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut mpdfu_editing::insert::model::TextAlignment,
    name: &str,
) {
    use mpdfu_editing::insert::model::TextAlignment;
    let response = egui::ComboBox::from_id_salt(id)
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
    crate::a11y::name_combo(&response.response, name);
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "egui's widget-info closure needs an owned name for its deferred call"
)]
fn name_widget(
    response: egui::Response,
    role: egui::WidgetType,
    accessible_name: String,
) -> egui::Response {
    response.widget_info(|| egui::WidgetInfo::labeled(role, true, accessible_name.clone()));
    response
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
                let response = ui.add(
                    egui::DragValue::new(&mut color[index])
                        .speed(0.01)
                        .range(0.0..=1.0)
                        .prefix(format!("{}: ", t(label))),
                );
                crate::a11y::name_spin(&response, t(label));
            }
        });
    });
}

fn font_size_row(ui: &mut egui::Ui, id: &str, size: &mut f64) {
    ui.label(t(TextId::INSERT_SIZE));
    ui.push_id(id, |ui| {
        let response = ui.add(egui::DragValue::new(size).speed(0.5).range(1.0..=1000.0));
        crate::a11y::name_spin(&response, t(TextId::INSERT_SIZE));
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
            ui.selectable_value(
                &mut self.mode,
                EditingMode::Compress,
                t(TextId::EDITING_MODE_COMPRESS),
            );
            ui.selectable_value(
                &mut self.mode,
                EditingMode::Redact,
                t(TextId::EDITING_MODE_REDACT),
            );
            ui.selectable_value(
                &mut self.mode,
                EditingMode::Annotate,
                t(TextId::EDITING_MODE_ANNOTATE),
            );
            ui.selectable_value(
                &mut self.mode,
                EditingMode::Edit,
                t(TextId::EDITING_MODE_EDIT),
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
        let response = ui.add(
            egui::TextEdit::multiline(&mut self.insert_form.inputs)
                .hint_text(t(TextId::INSERT_INPUTS_HINT))
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        crate::a11y::name_text(&response, t(TextId::INSERT_INPUTS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::INSERT_PASSWORD));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.insert_form.password)
                    .password(true)
                    .hint_text(t(TextId::INSERT_PASSWORD_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::INSERT_PASSWORD));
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
                let response = ui.text_edit_singleline(&mut self.insert_form.watermark_text);
                crate::a11y::name_text(&response, t(TextId::INSERT_TEXT));
                ui.end_row();
                ui.label(t(TextId::INSERT_IMAGE));
                let response = ui.text_edit_singleline(&mut self.insert_form.watermark_image);
                crate::a11y::name_text(&response, t(TextId::INSERT_IMAGE));
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.watermark_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_PAGES));
                ui.end_row();
                ui.label(t(TextId::INSERT_POSITION));
                position_combo(
                    ui,
                    "wm_position",
                    &mut self.insert_form.watermark_position,
                    t(TextId::INSERT_POSITION),
                );
                ui.end_row();
                font_size_row(ui, "wm_size", &mut self.insert_form.watermark_size);
                ui.end_row();
                ui.label(t(TextId::INSERT_FONT));
                font_combo(
                    ui,
                    "wm_font",
                    &mut self.insert_form.watermark_font,
                    t(TextId::INSERT_FONT),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_OPACITY));
                let response = ui.add(egui::Slider::new(
                    &mut self.insert_form.watermark_opacity,
                    0.0..=1.0,
                ));
                crate::a11y::name_spin(&response, t(TextId::INSERT_OPACITY));
                ui.end_row();
                ui.label(t(TextId::INSERT_ROTATION));
                let response = ui.add(
                    egui::DragValue::new(&mut self.insert_form.watermark_rotation)
                        .speed(1.0)
                        .range(-360.0..=360.0),
                );
                crate::a11y::name_spin(&response, t(TextId::INSERT_ROTATION));
                ui.end_row();
                ui.label(t(TextId::INSERT_SCALE));
                let response = ui.add(egui::Slider::new(
                    &mut self.insert_form.watermark_scale,
                    0.05..=1.0,
                ));
                crate::a11y::name_spin(&response, t(TextId::INSERT_SCALE));
                ui.end_row();
            });
        color_row(ui, "wm_color", &mut self.insert_form.watermark_color);
    }

    fn render_insert_header_footer(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_header_footer_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_HEADER));
                let response = ui.text_edit_singleline(&mut self.insert_form.header);
                crate::a11y::name_text(&response, t(TextId::INSERT_HEADER));
                ui.end_row();
                ui.label(t(TextId::INSERT_FOOTER));
                let response = ui.text_edit_singleline(&mut self.insert_form.footer);
                crate::a11y::name_text(&response, t(TextId::INSERT_FOOTER));
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.header_footer_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_PAGES));
                ui.end_row();
                ui.label(t(TextId::INSERT_ALIGN));
                alignment_combo(
                    ui,
                    "hf_align",
                    &mut self.insert_form.header_footer_alignment,
                    t(TextId::INSERT_ALIGN),
                );
                ui.end_row();
                font_size_row(ui, "hf_size", &mut self.insert_form.header_footer_size);
                ui.end_row();
                ui.label(t(TextId::INSERT_FONT));
                font_combo(
                    ui,
                    "hf_font",
                    &mut self.insert_form.header_footer_font,
                    t(TextId::INSERT_FONT),
                );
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
                    let response =
                        ui.add(egui::DragValue::new(value).speed(1.0).range(0.0..=1000.0));
                    crate::a11y::name_spin(&response, t(label));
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
                let response = ui.text_edit_singleline(&mut self.insert_form.number_format);
                crate::a11y::name_text(&response, t(TextId::INSERT_NUMBER_FORMAT));
                ui.end_row();
                ui.label(t(TextId::INSERT_NUMBER_START));
                let response = ui.add(
                    egui::DragValue::new(&mut self.insert_form.number_start).range(1..=u32::MAX),
                );
                crate::a11y::name_spin(&response, t(TextId::INSERT_NUMBER_START));
                ui.end_row();
                ui.label(t(TextId::INSERT_POSITION));
                position_combo(
                    ui,
                    "pn_position",
                    &mut self.insert_form.number_position,
                    t(TextId::INSERT_POSITION),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.number_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_PAGES));
                ui.end_row();
                font_size_row(ui, "pn_size", &mut self.insert_form.number_size);
                ui.end_row();
                ui.label(t(TextId::INSERT_FONT));
                font_combo(
                    ui,
                    "pn_font",
                    &mut self.insert_form.number_font,
                    t(TextId::INSERT_FONT),
                );
                ui.end_row();
            });
        color_row(ui, "pn_color", &mut self.insert_form.number_color);
    }

    fn render_insert_pages(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_pages_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_SOURCE));
                let response = ui.text_edit_singleline(&mut self.insert_form.insert_source);
                crate::a11y::name_text(&response, t(TextId::INSERT_SOURCE));
                ui.end_row();
                ui.label(t(TextId::INSERT_SOURCE_PAGES));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.insert_source_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_SOURCE_PAGES));
                ui.end_row();
                ui.label(t(TextId::INSERT_INSERT_POSITION));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.insert_position)
                        .hint_text(t(TextId::INSERT_POSITION_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_INSERT_POSITION));
                ui.end_row();
            });
    }

    fn render_insert_image(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_image_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_IMAGE));
                let response = ui.text_edit_singleline(&mut self.insert_form.insert_image);
                crate::a11y::name_text(&response, t(TextId::INSERT_IMAGE));
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.insert_image_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_PAGES));
                ui.end_row();
                ui.label(t(TextId::INSERT_POSITION));
                position_combo(
                    ui,
                    "ii_position",
                    &mut self.insert_form.insert_image_placement,
                    t(TextId::INSERT_POSITION),
                );
                ui.end_row();
                ui.label(t(TextId::INSERT_WIDTH));
                let response = ui.text_edit_singleline(&mut self.insert_form.insert_image_width);
                crate::a11y::name_text(&response, t(TextId::INSERT_WIDTH));
                ui.end_row();
                ui.label(t(TextId::INSERT_HEIGHT));
                let response = ui.text_edit_singleline(&mut self.insert_form.insert_image_height);
                crate::a11y::name_text(&response, t(TextId::INSERT_HEIGHT));
                ui.end_row();
                ui.label(t(TextId::INSERT_OPACITY));
                let response = ui.add(egui::Slider::new(
                    &mut self.insert_form.insert_image_opacity,
                    0.0..=1.0,
                ));
                crate::a11y::name_spin(&response, t(TextId::INSERT_OPACITY));
                ui.end_row();
            });
    }

    fn render_insert_link(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("insert_link_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::INSERT_URL));
                let response = ui.text_edit_singleline(&mut self.insert_form.link_url);
                crate::a11y::name_text(&response, t(TextId::INSERT_URL));
                ui.end_row();
                ui.label(t(TextId::INSERT_REGION));
                let response = ui.text_edit_singleline(&mut self.insert_form.link_region);
                crate::a11y::name_text(&response, t(TextId::INSERT_REGION));
                ui.end_row();
                ui.label(t(TextId::INSERT_LINK_TEXT));
                let response = ui.text_edit_singleline(&mut self.insert_form.link_text);
                crate::a11y::name_text(&response, t(TextId::INSERT_LINK_TEXT));
                ui.end_row();
                ui.label(t(TextId::INSERT_PAGES));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.link_pages)
                        .hint_text(t(TextId::INSERT_PAGES_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_PAGES));
                ui.end_row();
                ui.label(t(TextId::INSERT_BORDER_WIDTH));
                let response = ui.add(
                    egui::DragValue::new(&mut self.insert_form.link_border_width)
                        .speed(0.1)
                        .range(0.0..=100.0),
                );
                crate::a11y::name_spin(&response, t(TextId::INSERT_BORDER_WIDTH));
                ui.end_row();
                ui.label(t(TextId::INSERT_HIGHLIGHT));
                highlight_combo(
                    ui,
                    "il_highlight",
                    &mut self.insert_form.link_highlight,
                    t(TextId::INSERT_HIGHLIGHT),
                );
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
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.out_dir)
                        .hint_text(t(TextId::INSERT_OUT_DIR_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_OUT_DIR));
                ui.end_row();
                ui.label(t(TextId::INSERT_OUTPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.insert_form.output)
                        .hint_text(t(TextId::INSERT_OUTPUT_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::INSERT_OUTPUT));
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
            let response = ui.text_edit_singleline(&mut self.insert_form.preset_name);
            crate::a11y::name_text(&response, t(TextId::INSERT_PRESET_NAME));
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

    fn render_job_progress(ui: &mut egui::Ui, job: Option<&Job>, idle: TextId) {
        match job {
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
                ui.label(egui::RichText::new(t(idle)).weak());
            }
        }
    }

    #[allow(clippy::too_many_lines, reason = "layout")]
    fn render_compress(&mut self, ui: &mut egui::Ui) {
        ui.label(t(TextId::COMPRESS_SUBTITLE));
        ui.separator();
        ui.heading(t(TextId::COMPRESS_INPUTS));
        egui::Grid::new("compress_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::COMPARE_LEFT_FILE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.compress_form.input)
                        .hint_text(t(TextId::COMPRESS_PATH_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_LEFT_FILE));
                ui.end_row();
                ui.label(t(TextId::COMPRESS_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.compress_form.password)
                        .password(true)
                        .hint_text(t(TextId::COMPRESS_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPRESS_PASSWORD));
                ui.end_row();
            });
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::COMPRESS_PROFILE));
            for (profile, label) in [
                (CompressionProfile::Screen, TextId::COMPRESS_PROFILE_SCREEN),
                (CompressionProfile::Ebook, TextId::COMPRESS_PROFILE_EBOOK),
                (
                    CompressionProfile::Printer,
                    TextId::COMPRESS_PROFILE_PRINTER,
                ),
                (
                    CompressionProfile::Custom {
                        dpi: 300,
                        quality: 78,
                    },
                    TextId::COMPRESS_PROFILE_CUSTOM,
                ),
            ] {
                ui.selectable_value(&mut self.compress_form.profile, profile, t(label));
            }
        });
        if matches!(
            self.compress_form.profile,
            CompressionProfile::Custom { .. }
        ) {
            ui.horizontal(|ui| {
                ui.label(t(TextId::COMPRESS_DPI));
                let response =
                    ui.add(egui::DragValue::new(&mut self.compress_form.dpi).range(24..=1200));
                crate::a11y::name_spin(&response, t(TextId::COMPRESS_DPI));
                ui.label(t(TextId::COMPRESS_QUALITY));
                let response =
                    ui.add(egui::DragValue::new(&mut self.compress_form.quality).range(10..=100));
                crate::a11y::name_spin(&response, t(TextId::COMPRESS_QUALITY));
            });
        }
        ui.separator();
        egui::Grid::new("compress_output")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::COMPRESS_OUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.compress_form.out_dir)
                        .hint_text(t(TextId::COMPRESS_OUTPUT_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPRESS_OUT_DIR));
                ui.end_row();
                ui.label(t(TextId::COMPRESS_OUTPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.compress_form.output)
                        .hint_text(t(TextId::COMPRESS_OUTPUT_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPRESS_OUTPUT));
                ui.end_row();
            });
        ui.checkbox(
            &mut self.compress_form.overwrite,
            t(TextId::COMPRESS_OVERWRITE),
        );
        ui.checkbox(&mut self.compress_form.dry_run, t(TextId::COMPRESS_DRY_RUN));

        ui.separator();
        ui.heading(t(TextId::COMPRESS_PREVIEW));
        self.refresh_compress_preview(ui.ctx());
        if ui.button(t(TextId::COMPRESS_REFRESH_PREVIEW)).clicked() {
            self.compress_preview_key.clear();
            self.refresh_compress_preview(ui.ctx());
        }
        if let Some(preview) = &self.compress_preview {
            ui.label(t_args(
                TextId::COMPRESS_BEFORE,
                &[("bytes", &preview.source_bytes.to_string())],
            ));
            ui.label(t_args(
                TextId::COMPRESS_AFTER,
                &[("bytes", &preview.projected_bytes.to_string())],
            ));
            ui.label(t_args(
                TextId::COMPRESS_DELTA,
                &[("bytes", &preview.delta_bytes.to_string())],
            ));
            ui.label(t_args(
                TextId::COMPRESS_RATIO,
                &[("value", &format!("{:.3}", preview.ratio))],
            ));
            if let Some(wrapper) = &self.compress_texture {
                let texture = &wrapper.0;
                ui.add(
                    egui::Image::new(texture)
                        .fit_to_exact_size(texture.size_vec2() * 0.4)
                        .alt_text(t(TextId::A11Y_COMPRESS_PREVIEW)),
                );
            }
            if !preview.summary.warnings.is_empty() {
                ui.label(t(TextId::COMPRESS_WARNINGS));
                for warning in &preview.summary.warnings {
                    ui.label(warning);
                }
            }
        } else {
            ui.label(t(TextId::COMPRESS_NO_PREVIEW));
        }
        ui.label(egui::RichText::new(t(TextId::COMPRESS_PREVIEW_NOTE)).weak());

        ui.separator();
        ui.horizontal(|ui| {
            let run = ui.add_enabled(
                self.compress_job.is_none(),
                egui::Button::new(t(TextId::COMPRESS_RUN)),
            );
            if run.clicked() {
                self.start_compress();
            }
            let cancel = ui.add_enabled(
                self.compress_job.is_some(),
                egui::Button::new(t(TextId::COMPRESS_CANCEL)),
            );
            if cancel.clicked() {
                self.request_compress_cancel();
            }
        });
        Self::render_job_progress(
            ui,
            self.compress_job.and_then(|id| self.jobs.get(id)),
            TextId::COMPRESS_IDLE,
        );
        if self.compress_cancelled {
            ui.label(t(TextId::COMPRESS_CANCELLED));
        }
        if let Some(error) = &self.compress_error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
        }
        if let Some(outcome) = &self.compress_outcome {
            ui.separator();
            ui.heading(t(TextId::COMPRESS_RESULT));
            ui.label(outcome.summary_text());
            ui.label(t(TextId::COMPRESS_OUTPUTS));
            ui.label(outcome.output.display().to_string());
            if !outcome.warnings.is_empty() {
                ui.label(t(TextId::COMPRESS_WARNINGS));
                for warning in &outcome.warnings {
                    ui.label(warning);
                }
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        reason = "layout"
    )]
    fn render_redact(&mut self, ui: &mut egui::Ui) {
        ui.label(t(TextId::REDACT_SUBTITLE));
        ui.separator();
        ui.heading(t(TextId::REDACT_INPUTS));
        egui::Grid::new("redact_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::COMPARE_LEFT_FILE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.redact_form.input)
                        .hint_text(t(TextId::COMPRESS_PATH_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::COMPARE_LEFT_FILE));
                ui.end_row();
                ui.label(t(TextId::REDACT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.redact_form.password)
                        .password(true)
                        .hint_text(t(TextId::COMPRESS_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::REDACT_PASSWORD));
                ui.end_row();
                ui.label(t(TextId::REDACT_PAGE));
                let response =
                    ui.add(egui::DragValue::new(&mut self.redact_form.page).range(1..=u32::MAX));
                crate::a11y::name_spin(&response, t(TextId::REDACT_PAGE));
                ui.end_row();
                ui.label(t(TextId::REDACT_DPI));
                let response =
                    ui.add(egui::DragValue::new(&mut self.redact_form.dpi).range(24.0..=600.0));
                crate::a11y::name_spin(&response, t(TextId::REDACT_DPI));
                ui.end_row();
            });
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.redact_form.rect_text)
                    .hint_text(t(TextId::REDACT_RECT_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::REDACT_RECT_HINT));
            if ui.button(t(TextId::REDACT_ADD_RECT)).clicked() {
                if let Err(error) = self.redact_form.add_rect() {
                    self.redact_error =
                        Some(ErrorReport::from_error(&error, t(TextId::REDACT_JOB_LABEL)));
                }
            }
        });
        ui.heading(t(TextId::REDACT_RECT_LIST));
        if self.redact_form.rects.is_empty() {
            ui.label(t(TextId::REDACT_NO_RECTS));
        } else {
            let mut remove: Option<usize> = None;
            for (index, rect) in self.redact_form.rects.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "{}: {} {} {} {}",
                        rect.page, rect.x, rect.y, rect.width, rect.height
                    ));
                    if ui.button(t(TextId::REDACT_REMOVE_RECT)).clicked() {
                        remove = Some(index);
                    }
                });
            }
            if let Some(index) = remove {
                self.redact_form.remove_rect(index);
            }
        }

        ui.separator();
        ui.heading(t(TextId::REDACT_PREVIEW));
        self.refresh_redact_preview(ui.ctx());
        if let Some((page, wrapper, width_points, height_points)) = &self.redact_preview {
            let texture = &wrapper.0;
            let page_px = texture.size_vec2();
            let scale = (ui.available_width() / page_px.x).min(1.0);
            let size = page_px * scale;
            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            for target in self
                .redact_form
                .rects
                .iter()
                .filter(|rect| rect.page == *page)
            {
                if *width_points <= 0.0 || *height_points <= 0.0 {
                    continue;
                }
                let left = rect.min.x + (target.x / width_points * f64::from(size.x)) as f32;
                let right = rect.min.x
                    + ((target.x + target.width) / width_points * f64::from(size.x)) as f32;
                let top = rect.min.y
                    + ((height_points - target.y - target.height) / height_points
                        * f64::from(size.y)) as f32;
                let bottom = rect.min.y
                    + ((height_points - target.y) / height_points * f64::from(size.y)) as f32;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(egui::pos2(left, top), egui::pos2(right, bottom)),
                    0.0,
                    egui::Color32::BLACK,
                );
            }
        } else {
            ui.label(t(TextId::COMPRESS_NO_PREVIEW));
        }
        ui.label(egui::RichText::new(t(TextId::REDACT_PREVIEW_NOTE)).weak());

        ui.separator();
        egui::Grid::new("redact_output")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::REDACT_OUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.redact_form.out_dir)
                        .hint_text(t(TextId::COMPRESS_OUTPUT_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::REDACT_OUT_DIR));
                ui.end_row();
                ui.label(t(TextId::REDACT_OUTPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.redact_form.output)
                        .hint_text(t(TextId::COMPRESS_OUTPUT_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::REDACT_OUTPUT));
                ui.end_row();
            });
        ui.checkbox(&mut self.redact_form.overwrite, t(TextId::REDACT_OVERWRITE));
        ui.checkbox(&mut self.redact_form.dry_run, t(TextId::REDACT_DRY_RUN));
        ui.label(egui::RichText::new(t(TextId::REDACT_CONFIRM_CONSEQUENCE)).weak());
        ui.checkbox(&mut self.redact_form.confirmed, t(TextId::REDACT_CONFIRM));

        ui.separator();
        ui.horizontal(|ui| {
            let run = ui.add_enabled(
                self.redact_job.is_none()
                    && (self.redact_form.confirmed || self.redact_form.dry_run),
                egui::Button::new(t(TextId::REDACT_RUN)),
            );
            if run.clicked() {
                self.start_redact();
            }
            let cancel = ui.add_enabled(
                self.redact_job.is_some(),
                egui::Button::new(t(TextId::REDACT_CANCEL)),
            );
            if cancel.clicked() {
                self.request_redact_cancel();
            }
        });
        Self::render_job_progress(
            ui,
            self.redact_job.and_then(|id| self.jobs.get(id)),
            TextId::REDACT_IDLE,
        );
        if self.redact_cancelled {
            ui.label(t(TextId::REDACT_CANCELLED));
        }
        if let Some(error) = &self.redact_error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
        }
        if let Some(outcome) = &self.redact_outcome {
            ui.separator();
            ui.heading(t(TextId::REDACT_RESULT));
            ui.label(outcome.summary_text());
            ui.label(t(TextId::REDACT_OUTPUTS));
            ui.label(outcome.output.display().to_string());
            if !outcome.warnings.is_empty() {
                ui.label(t(TextId::REDACT_WARNINGS));
                for warning in &outcome.warnings {
                    ui.label(warning);
                }
            }
        }
    }
}

impl ScreenView for EditingScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        self.poll_insert_job();
        self.poll_compress_job();
        self.poll_redact_job();
        self.edit.poll_job(&mut self.jobs);
        egui::ScrollArea::vertical()
            .id_salt("editing_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                self.render_mode_selector(ui);
                ui.separator();
                match self.mode {
                    EditingMode::Compare => self.render_compare(ui),
                    EditingMode::Insert => self.render_insert(ui),
                    EditingMode::Compress => self.render_compress(ui),
                    EditingMode::Redact => self.render_redact(ui),
                    EditingMode::Annotate => {
                        let egui_ctx = ui.ctx().clone();
                        self.annotate.render(ui, &egui_ctx, &mut self.jobs);
                    }
                    EditingMode::Edit => self.render_edit(ui),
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
fn texture_from_render(
    ctx: &egui::Context,
    page: &mpdfu_engine::RenderedPage,
) -> Option<egui::TextureHandle> {
    let width = usize::try_from(page.width_px).ok()?;
    let height = usize::try_from(page.height_px).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &page.rgba8);
    Some(ctx.load_texture("editing_preview", image, egui::TextureOptions::LINEAR))
}

#[allow(clippy::cast_precision_loss, reason = "size")]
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
        CompareView, DiffEntry, EditJobKind, EditingMode, EditingScreen, ExportStatus,
        InsertPresets, InsertTool, RedactForm, entries_from_report, entry_label, write_report,
    };
    use crate::a11y::test_support::{Snapshot, assert_named_role, assert_toggled, assert_value};
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_editing::compare::model::{
        CompareParameters, CompareReport, CompareSummary, DiffRegion, PageComparison,
        PageCountComparison, PageDimensions, PageSide, PageSizeEntry, PageStatus, PixelRect,
    };
    use mpdfu_engine::CompressionProfile;
    use std::fmt::Write as _;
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

    fn accesskit_frames(
        screen: &mut EditingScreen,
        steps: usize,
    ) -> (
        Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
        Vec<String>,
    ) {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut focused_names = Vec::new();
        let mut nodes = Vec::new();
        let mut actions = Vec::new();
        let locale = Locale::from_tag("en-US");
        for step in 0..steps {
            let mut input = egui::RawInput::default();
            if step > 0 {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let output = context.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut screen_context = ScreenContext {
                        locale: &locale,
                        active_document: None,
                        actions: &mut actions,
                    };
                    screen.render(ui, &mut screen_context);
                });
            });
            if let Some(update) = output.platform_output.accesskit_update {
                if let Some((_, focused)) = update.nodes.iter().find(|(id, _)| *id == update.focus)
                    && let Some(name) = focused.label()
                {
                    focused_names.push(name.to_owned());
                }
                nodes = update.nodes;
            }
        }
        (nodes, focused_names)
    }

    fn snapshot_of(screen: &mut EditingScreen, steps: usize) -> Snapshot {
        let (nodes, focused) = accesskit_frames(screen, steps);
        Snapshot { nodes, focused }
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
    #[allow(
        clippy::too_many_lines,
        reason = "one headless AccessKit assertion set covers every editing workspace"
    )]
    fn every_editing_workspace_exposes_named_controls_and_values() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("a11y-workspaces.pdf");
        std::fs::write(&input, text_pdf(&["WORKSPACE-TEXT"]))?;
        let path = input.display().to_string();
        let mut screen = screen();

        // Compare workspace.
        screen.form.left_path = path.clone();
        let snap = snapshot_of(&mut screen, 18);
        assert_named_role(
            &snap,
            t(TextId::COMPARE_LEFT_FILE),
            egui::accesskit::Role::TextInput,
        );
        assert_named_role(
            &snap,
            t(TextId::COMPARE_RIGHT_PASSWORD),
            egui::accesskit::Role::PasswordInput,
        );
        assert_value(&snap, t(TextId::COMPARE_LEFT_FILE), &path);

        // Insert workspace (watermark tool is the default).
        screen.mode = EditingMode::Insert;
        screen.insert_form.watermark_text = "WM-ACCESSIBLE".to_owned();
        let snap = snapshot_of(&mut screen, 30);
        assert_value(&snap, t(TextId::INSERT_TEXT), "WM-ACCESSIBLE");
        assert_named_role(
            &snap,
            t(TextId::INSERT_POSITION),
            egui::accesskit::Role::ComboBox,
        );
        assert_named_role(
            &snap,
            t(TextId::INSERT_PAGES),
            egui::accesskit::Role::TextInput,
        );

        // Compress workspace, including the checked-state of its options.
        screen.mode = EditingMode::Compress;
        screen.compress_form.input = path.clone();
        let snap = snapshot_of(&mut screen, 18);
        assert_value(&snap, t(TextId::COMPARE_LEFT_FILE), &path);
        assert_named_role(
            &snap,
            t(TextId::COMPRESS_PASSWORD),
            egui::accesskit::Role::PasswordInput,
        );
        assert_toggled(
            &snap,
            t(TextId::COMPRESS_OVERWRITE),
            egui::accesskit::Toggled::False,
        );

        // Redact workspace.
        screen.mode = EditingMode::Redact;
        screen.redact_form.rect_text = "10,20,30,40".to_owned();
        let snap = snapshot_of(&mut screen, 18);
        assert_value(&snap, t(TextId::REDACT_RECT_HINT), "10,20,30,40");
        assert_named_role(
            &snap,
            t(TextId::REDACT_PASSWORD),
            egui::accesskit::Role::PasswordInput,
        );
        Ok(())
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

    /// Small two-page text fixture for the compression/redaction workspaces.
    fn text_pdf(pages: &[&str]) -> Vec<u8> {
        let mut objects: Vec<(u32, String)> = Vec::new();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        let page_count = u32::try_from(pages.len()).unwrap_or(0);
        let page_ids: Vec<u32> = (0..page_count).map(|index| 3 + index * 2).collect();
        let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.len()
            ),
        ));
        for (index, page_id) in page_ids.iter().enumerate() {
            let mut content = String::from("0 0 1 rg 10 20 60 40 re f\n0 g\n");
            for (line_index, line) in pages[index].split(';').enumerate() {
                let y = 150.0 + f64::from(u32::try_from(line_index).unwrap_or(0)) * 30.0;
                let _ = writeln!(content, "BT /F1 14 Tf 20 {y} Td ({line}) Tj ET");
            }
            let content_id = page_id + 1;
            objects.push((
                *page_id,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
                 /Contents "
                    .to_owned()
                    + &format!("{content_id} 0 R")
                    + " /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 \
                       /BaseFont /Helvetica >> >> >> >>",
            ));
            objects.push((
                content_id,
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    content.len(),
                    content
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

    fn wait_for_compress_job(screen: &mut EditingScreen) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while screen.compress_job.is_some() && std::time::Instant::now() < deadline {
            screen.poll_compress_job();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn wait_for_redact_job(screen: &mut EditingScreen) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while screen.redact_job.is_some() && std::time::Instant::now() < deadline {
            screen.poll_redact_job();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn compress_and_redact_modes_render_headlessly() {
        let mut screen = screen();
        for mode in [EditingMode::Compress, EditingMode::Redact] {
            screen.mode = mode;
            render(&mut screen);
        }
        assert_eq!(screen.compress_form.profile, CompressionProfile::Ebook);
        assert!(
            !screen.redact_form.confirmed,
            "redaction starts unconfirmed"
        );
    }

    #[test]
    fn annotate_mode_renders_headlessly_without_regressing_other_modes() {
        let mut screen = screen();
        for mode in [
            EditingMode::Compare,
            EditingMode::Insert,
            EditingMode::Compress,
            EditingMode::Redact,
            EditingMode::Annotate,
        ] {
            screen.mode = mode;
            render(&mut screen);
        }
        assert_eq!(screen.mode, EditingMode::Annotate);
        assert!(
            !screen.annotate.form.confirmed,
            "permanent whiteout starts unconfirmed"
        );
    }

    #[test]
    fn compress_preview_and_job_agree_with_the_written_output() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("gui-source.pdf");
        std::fs::write(
            &input,
            text_pdf(&["GUI COMPRESS ALPHA", "GUI COMPRESS BETA"]),
        )?;
        let mut screen = screen();
        screen.mode = EditingMode::Compress;
        screen.compress_form.input = input.display().to_string();
        screen.compress_form.profile = CompressionProfile::Printer;
        screen.compress_form.output = dir.path().join("compressed.pdf").display().to_string();
        screen.refresh_compress_preview(&egui::Context::default());
        let preview = screen
            .compress_preview
            .as_ref()
            .ok_or("no compress preview")?;
        assert_eq!(preview.source_bytes, std::fs::metadata(&input)?.len());
        let projected = preview.projected_bytes;
        render(&mut screen);
        screen.start_compress();
        wait_for_compress_job(&mut screen);
        assert!(screen.compress_error.is_none(), "compression job failed");
        let outcome = screen
            .compress_outcome
            .as_ref()
            .ok_or("no compress outcome")?;
        assert_eq!(outcome.output_bytes, projected);
        assert_eq!(
            outcome.output_bytes,
            std::fs::metadata(&outcome.output)?.len()
        );
        let reopened = mpdfu_engine::Document::open(&outcome.output, None)?;
        assert_eq!(reopened.page_count(), 2, "page count must be preserved");
        Ok(())
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "preview pixel coordinates are clamped to the rendered page"
    )]
    fn redact_confirmation_removes_sentinel_and_paints_black() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let inside = "GUI-SENTINEL-INSIDE-42";
        let outside_same = "GUI-SAME-PAGE-KEEP-77";
        let outside_other = "GUI-OTHER-PAGE-KEEP-11";
        let input = dir.path().join("gui-contract.pdf");
        std::fs::write(
            &input,
            text_pdf(&[&format!("{inside};{outside_same}"), outside_other]),
        )?;
        let before = std::fs::read(&input)?;
        let mut screen = screen();
        screen.mode = EditingMode::Redact;
        screen.redact_form.input = input.display().to_string();
        screen.redact_form.page = 1;
        screen.redact_form.rect_text = "10,100,120,60".to_owned();
        screen.redact_form.output = dir.path().join("redacted.pdf").display().to_string();
        screen.redact_form.add_rect()?;
        assert_eq!(screen.redact_form.rects.len(), 1);
        render(&mut screen);
        // The run button is gated on explicit confirmation.
        screen.start_redact();
        assert!(screen.redact_outcome.is_none());
        assert!(
            screen.redact_error.is_some(),
            "unconfirmed redaction must be refused"
        );
        screen.redact_error = None;
        screen.redact_form.confirmed = true;
        screen.start_redact();
        wait_for_redact_job(&mut screen);
        assert!(screen.redact_error.is_none(), "redaction job failed");
        let outcome = screen.redact_outcome.as_ref().ok_or("no redact outcome")?;
        let output = std::fs::read(&outcome.output)?;
        let inside_bytes = inside.as_bytes();
        assert!(
            !output
                .windows(inside_bytes.len())
                .any(|w| w == inside_bytes)
        );
        assert!(
            output
                .windows(outside_same.len())
                .any(|w| w == outside_same.as_bytes()),
            "outside-rect text on the redacted page must stay searchable"
        );
        assert!(
            output
                .windows(outside_other.len())
                .any(|w| w == outside_other.as_bytes()),
            "the untouched page must keep its text"
        );
        assert_eq!(std::fs::read(&input)?, before, "input must be untouched");
        let document = mpdfu_engine::Document::open(&outcome.output, None)?;
        let rendered = document.render_page_at_dpi(1, 150.0)?;
        let scale_x = f64::from(rendered.width_px) / 200.0;
        let scale_y = f64::from(rendered.height_px) / 200.0;
        let x = (70.0 * scale_x) as usize;
        let y = ((200.0 - 130.0) * scale_y) as usize;
        let index = (y * rendered.width_px as usize + x) * 4;
        assert_eq!(&rendered.rgba8[index..index + 3], &[0, 0, 0]);
        Ok(())
    }

    #[test]
    fn redact_rectangle_model_validates_and_removes_entries() -> TestResult<()> {
        let mut form = RedactForm {
            rect_text: "1,2,3".to_owned(),
            ..RedactForm::default()
        };
        assert!(form.add_rect().is_err());
        form.rect_text = "10,20,30,40".to_owned();
        form.add_rect()?;
        assert_eq!(form.rects.len(), 1);
        form.rect_text = "invalid,x,y,z".to_owned();
        assert!(form.add_rect().is_err());
        form.remove_rect(0);
        assert!(form.rects.is_empty());
        form.remove_rect(9);
        assert!(form.rects.is_empty());
        Ok(())
    }

    // ---- Edit workspace --------------------------------------------------

    fn edit_screen_with(path: &Path) -> EditingScreen {
        let mut screen = screen();
        screen.mode = EditingMode::Edit;
        screen.edit.input = path.display().to_string();
        screen.edit.open();
        screen
    }

    fn edit_target_id(screen: &EditingScreen, text: &str) -> TestResult<String> {
        screen
            .edit
            .session()
            .ok_or("no edit session")?
            .page(1)?
            .objects
            .into_iter()
            .find(|object| object.text.as_deref() == Some(text))
            .map(|object| object.id)
            .ok_or_else(|| format!("no object with text {text}").into())
    }

    fn snapshot(screen: &mut EditingScreen) -> TestResult<Vec<u8>> {
        Ok(screen.edit.session_mut().ok_or("no session")?.snapshot()?)
    }

    fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    #[test]
    fn edit_mode_renders_headlessly_alongside_every_other_mode() {
        let mut screen = screen();
        for mode in [
            EditingMode::Compare,
            EditingMode::Insert,
            EditingMode::Compress,
            EditingMode::Redact,
            EditingMode::Annotate,
            EditingMode::Edit,
        ] {
            screen.mode = mode;
            render(&mut screen);
        }
        assert_eq!(screen.mode, EditingMode::Edit);
        assert!(!t(TextId::EDIT_HELP_BODY).trim().is_empty());
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one headless AccessKit assertion covers the editing control surface"
    )]
    fn edit_controls_are_accessible_and_keyboard_reachable() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-a11y.pdf");
        std::fs::write(&input, text_pdf(&["ACCESSIBLE-TEXT"]))?;
        let mut screen = edit_screen_with(&input);
        let selected = edit_target_id(&screen, "ACCESSIBLE-TEXT")?;
        screen.edit.selected = vec![selected];
        let (nodes, focused_names) = accesskit_frames(&mut screen, 180);
        let names: Vec<&str> = nodes.iter().filter_map(|(_, node)| node.label()).collect();
        let role_of = |name: &str| {
            nodes
                .iter()
                .find(|(_, node)| node.label() == Some(name))
                .map(|(_, node)| node.role())
        };
        for name in [
            t(TextId::A11Y_EDIT_CANVAS),
            "Page 1 of 1",
            t(TextId::A11Y_EDIT_TEXT_FIELD),
            t(TextId::A11Y_EDIT_FONT_FAMILY_INPUT),
            t(TextId::A11Y_EDIT_FONT_FAMILY_PICKER),
            t(TextId::EDIT_FONT_STYLE),
            t(TextId::EDIT_FONT_SIZE),
            t(TextId::EDIT_POSITION_X),
            t(TextId::EDIT_POSITION_Y),
            t(TextId::EDIT_SIZE_W),
            t(TextId::EDIT_SIZE_H),
            t(TextId::EDIT_MOVE_DX),
            t(TextId::EDIT_MOVE_DY),
            t(TextId::EDIT_RESIZE_SX),
            t(TextId::EDIT_RESIZE_SY),
            t(TextId::EDIT_GEOMETRY_WIDTH),
            t(TextId::EDIT_GEOMETRY_HEIGHT),
            t(TextId::EDIT_MARGIN),
            t(TextId::EDIT_ROTATION),
            t(TextId::EDIT_TOOL_TEXT),
            t(TextId::EDIT_TOOL_INSERT_TEXT),
            t(TextId::EDIT_TOOL_INSERT_IMAGE),
            t(TextId::EDIT_TOOL_SELECT),
            t(TextId::EDIT_UNDO),
            t(TextId::EDIT_REDO),
            t(TextId::EDIT_SAVE_AS),
            t(TextId::A11Y_EDIT_RESIZE_HANDLE),
        ] {
            assert!(
                names.contains(&name),
                "expected accessible editor control {name}; nodes: {names:?}"
            );
        }
        assert_eq!(
            role_of(t(TextId::A11Y_EDIT_CANVAS)),
            Some(egui::accesskit::Role::Image)
        );
        assert_eq!(role_of("Page 1 of 1"), Some(egui::accesskit::Role::Button));
        assert_eq!(
            role_of(t(TextId::A11Y_EDIT_TEXT_FIELD)),
            Some(egui::accesskit::Role::TextInput)
        );
        assert_eq!(
            role_of(t(TextId::EDIT_FONT_SIZE)),
            Some(egui::accesskit::Role::SpinButton)
        );
        assert_eq!(
            role_of(t(TextId::A11Y_EDIT_FONT_FAMILY_PICKER)),
            Some(egui::accesskit::Role::ComboBox)
        );
        assert_eq!(
            role_of(t(TextId::EDIT_GEOMETRY_WIDTH)),
            Some(egui::accesskit::Role::SpinButton)
        );
        assert_eq!(
            role_of(t(TextId::EDIT_UNDO)),
            Some(egui::accesskit::Role::Button)
        );
        assert_eq!(
            role_of(t(TextId::EDIT_SAVE_AS)),
            Some(egui::accesskit::Role::Button)
        );
        assert_eq!(
            role_of(t(TextId::A11Y_EDIT_RESIZE_HANDLE)),
            Some(egui::accesskit::Role::Button)
        );
        for focused_control in [
            t(TextId::A11Y_EDIT_TEXT_FIELD),
            t(TextId::EDIT_GEOMETRY_WIDTH),
            t(TextId::EDIT_SAVE_AS),
        ] {
            assert!(
                focused_names.iter().any(|name| name == focused_control),
                "keyboard focus should visit {focused_control}: {focused_names:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn edit_open_lists_objects_and_renders_a_live_preview() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-input.pdf");
        std::fs::write(
            &input,
            text_pdf(&["EDIT-KEEP-11;EDIT-TARGET-22", "EDIT-PAGE2-33"]),
        )?;
        let mut screen = edit_screen_with(&input);
        assert!(screen.edit.session().is_some());
        assert_eq!(screen.edit.tab_count(), 1);
        assert_eq!(screen.edit.session().ok_or("no session")?.page_count(), 2);
        let objects = screen.edit.session().ok_or("no session")?.page(1)?.objects;
        assert_eq!(objects.len(), 3, "one shape and two text runs");
        render(&mut screen);
        screen.edit.refresh_preview(&egui::Context::default());
        assert!(
            screen.edit.preview.is_some(),
            "the working page must be rendered"
        );
        Ok(())
    }

    #[test]
    fn edit_text_apply_and_save_reopens_with_expected_content() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-text.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-KEEP-11;EDIT-TARGET-22"]))?;
        let mut screen = edit_screen_with(&input);
        let id = edit_target_id(&screen, "EDIT-TARGET-22")?;
        screen.edit.selected = vec![id];
        screen.edit.edit_text = "GUI-EDITED-44".to_owned();
        screen.edit.size = 18.0;
        screen.edit.apply_text();
        render(&mut screen);
        assert!(screen.edit.session().ok_or("no session")?.is_dirty());
        let out = dir.path().join("editor-text-out.pdf");
        screen.edit.run_blocking(EditJobKind::SaveAs {
            path: out.clone(),
            overwrite: false,
        })?;
        let bytes = std::fs::read(&out)?;
        assert!(contains_bytes(&bytes, "GUI-EDITED-44"));
        assert!(!contains_bytes(&bytes, "EDIT-TARGET-22"));
        assert!(contains_bytes(&bytes, "EDIT-KEEP-11"));
        assert!(!screen.edit.session().ok_or("no session")?.is_dirty());
        Ok(())
    }

    #[test]
    fn background_save_revision_does_not_clear_newer_edits() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-revision.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-KEEP-11;EDIT-TARGET-22"]))?;
        let mut screen = edit_screen_with(&input);
        let id = edit_target_id(&screen, "EDIT-TARGET-22")?;
        let key = screen.edit.active_key.clone();
        let session = screen.edit.session_mut().ok_or("no edit session")?;
        session.apply(&mpdfu_editing::EditCommand::Move {
            page: 1,
            ids: vec![id.clone()],
            dx: 4.0,
            dy: 0.0,
        })?;
        let save_revision = session.revision();
        let saved_snapshot = session.snapshot()?;
        screen
            .edit
            .clear_dirty_if_revision_matches(&key, save_revision);
        assert!(!screen.edit.session().ok_or("no edit session")?.is_dirty());

        screen.edit.session_mut().ok_or("no edit session")?.apply(
            &mpdfu_editing::EditCommand::Move {
                page: 1,
                ids: vec![id],
                dx: 12.0,
                dy: 0.0,
            },
        )?;
        let newer_snapshot = snapshot(&mut screen)?;
        assert_ne!(saved_snapshot, newer_snapshot);
        screen
            .edit
            .clear_dirty_if_revision_matches(&key, save_revision);
        assert!(
            screen.edit.session().ok_or("no edit session")?.is_dirty(),
            "a completion for an older revision must not mark the active document clean"
        );
        assert_eq!(snapshot(&mut screen)?, newer_snapshot);
        Ok(())
    }

    #[test]
    fn background_save_clears_dirty_only_after_successful_commit() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-background-save.pdf");
        std::fs::write(&input, text_pdf(&["BACKGROUND-SAVE"]))?;
        let mut screen = edit_screen_with(&input);
        let id = edit_target_id(&screen, "BACKGROUND-SAVE")?;
        screen.edit.selected = vec![id];
        screen.edit.dx = 7.0;
        screen.edit.move_selected();
        assert!(screen.edit.session().ok_or("no edit session")?.is_dirty());

        let output = dir.path().join("background-save-output.pdf");
        screen.edit.start_job(
            &mut screen.jobs,
            EditJobKind::SaveAs {
                path: output.clone(),
                overwrite: false,
            },
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while screen.edit.job.is_some() && std::time::Instant::now() < deadline {
            screen.edit.poll_job(&mut screen.jobs);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(screen.edit.job.is_none(), "background save did not finish");
        assert!(output.is_file());
        assert!(!screen.edit.session().ok_or("no edit session")?.is_dirty());
        assert!(
            mpdfu_engine::Document::open(&output, None)?.page_count() > 0,
            "background output must reopen"
        );
        Ok(())
    }

    #[test]
    fn cancelled_save_and_extraction_jobs_leave_outputs_and_session_untouched() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-cancel.pdf");
        let original = text_pdf(&["CANCEL-KEEP"]);
        std::fs::write(&input, &original)?;
        let mut session = mpdfu_editing::EditSession::open(&input, None)?;
        session.apply(&mpdfu_editing::EditCommand::Move {
            page: 1,
            ids: vec!["t0".to_owned()],
            dx: 5.0,
            dy: 0.0,
        })?;
        let snapshot = session.snapshot()?;
        let image_dir = dir.path().join("images");
        std::fs::create_dir(&image_dir)?;

        let jobs_to_cancel = [
            EditJobKind::SaveAs {
                path: dir.path().join("cancelled-save.pdf"),
                overwrite: false,
            },
            EditJobKind::ExtractPages {
                pages: vec![1],
                path: dir.path().join("cancelled-pages.pdf"),
            },
            EditJobKind::ExtractImages {
                dir: image_dir.clone(),
            },
        ];
        for kind in jobs_to_cancel {
            let forked = session.fork_for_job()?;
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let mut jobs = super::JobManager::new();
            let id = jobs.spawn(t(TextId::EDIT_JOB_LABEL), move |ctx| {
                let observer = super::JobEditObserver { ctx };
                let _ = ready_tx.send(());
                let _ = release_rx.recv();
                let result = super::run_edit_job(forked, kind, &observer);
                let cancelled = result.as_ref().is_err_and(|error| {
                    error.category() == mpdfu_runtime::error::ErrorCategory::Cancelled
                });
                observer.finish(if cancelled {
                    super::Terminal::Cancelled
                } else {
                    match &result {
                        Ok(_) => super::Terminal::Succeeded,
                        Err(error) => super::Terminal::Failed(error.to_string()),
                    }
                });
                let _ = result_tx.send(cancelled);
            });
            ready_rx.recv()?;
            jobs.request_cancel(id);
            release_tx.send(())?;
            assert!(
                result_rx.recv()?,
                "the worker must acknowledge cancellation"
            );
            jobs.poll();
            assert!(
                jobs.get(id).is_some_and(|job| job.status().is_terminal()),
                "the cancelled job must reach a terminal status promptly"
            );
        }

        assert!(session.is_dirty());
        assert_eq!(session.snapshot()?, snapshot);
        assert_eq!(std::fs::read(&input)?, original);
        assert!(!dir.path().join("cancelled-save.pdf").exists());
        assert!(!dir.path().join("cancelled-pages.pdf").exists());
        assert_eq!(std::fs::read_dir(image_dir)?.count(), 0);
        assert_eq!(
            std::fs::read_dir(dir.path())?.count(),
            2,
            "cancellation must leave no staging files behind"
        );
        Ok(())
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "preview pixel coordinates are bounded by the rendered page"
    )]
    fn edit_move_resize_delete_keep_surrounding_pixels_unchanged() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-pixels.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-KEEP-11;EDIT-TARGET-22"]))?;
        let mut screen = edit_screen_with(&input);
        let id = edit_target_id(&screen, "EDIT-TARGET-22")?;
        let region = {
            let session = screen.edit.session().ok_or("no session")?;
            session
                .page(1)?
                .objects
                .into_iter()
                .find(|object| object.id == id)
                .map(|object| object.bounds)
                .ok_or("no target bounds")?
        };
        let before = screen
            .edit
            .session()
            .ok_or("no session")?
            .document()
            .render_page_at_dpi(1, 72.0)?;
        screen.edit.selected = vec![id.clone()];
        screen.edit.dx = 30.0;
        screen.edit.move_selected();
        let after = screen
            .edit
            .session()
            .ok_or("no session")?
            .document()
            .render_page_at_dpi(1, 72.0)?;
        let mut changed_outside = 0_usize;
        for y in 0..before.height_px as usize {
            for x in 0..before.width_px as usize {
                let px = x as f64;
                let py = 200.0 - y as f64;
                if px >= region.x1 - 5.0
                    && px <= region.x2 + 35.0
                    && py >= region.y1 - 5.0
                    && py <= region.y2 + 5.0
                {
                    continue;
                }
                let index = (y * before.width_px as usize + x) * 4;
                if before.rgba8[index..index + 4] != after.rgba8[index..index + 4] {
                    changed_outside += 1;
                }
            }
        }
        assert_eq!(changed_outside, 0, "surrounding content moved unexpectedly");
        screen.edit.sx = 1.3;
        screen.edit.resize_selected();
        screen.edit.delete();
        let bytes = snapshot(&mut screen)?;
        assert!(!contains_bytes(&bytes, "EDIT-TARGET-22"));
        assert!(contains_bytes(&bytes, "EDIT-KEEP-11"));
        Ok(())
    }

    #[test]
    fn edit_undo_redo_fifty_steps_survive_tab_switches() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("editor-tab-a.pdf");
        let second = dir.path().join("editor-tab-b.pdf");
        std::fs::write(&first, text_pdf(&["EDIT-A-1;EDIT-A-2"]))?;
        std::fs::write(&second, text_pdf(&["EDIT-B-1;EDIT-B-2"]))?;
        let mut screen = edit_screen_with(&first);
        screen.edit.input = second.display().to_string();
        screen.edit.open();
        assert_eq!(screen.edit.tab_count(), 2);

        screen.edit.activate(&first.display().to_string());
        let original = snapshot(&mut screen)?;
        let id = edit_target_id(&screen, "EDIT-A-2")?;
        screen.edit.selected = vec![id.clone()];
        screen.edit.dx = 1.0;
        for _ in 0..50 {
            screen.edit.move_selected();
        }
        assert_eq!(screen.edit.session().ok_or("no session")?.undo_depth(), 50);
        let final_bytes = snapshot(&mut screen)?;

        // Switching tabs neither loses nor corrupts either history.
        screen.edit.activate(&second.display().to_string());
        assert_eq!(screen.edit.session().ok_or("no session")?.undo_depth(), 0);
        screen.edit.activate(&first.display().to_string());
        assert_eq!(screen.edit.session().ok_or("no session")?.undo_depth(), 50);

        for _ in 0..50 {
            screen.edit.undo();
        }
        assert_eq!(snapshot(&mut screen)?, original);
        for _ in 0..50 {
            screen.edit.redo();
        }
        assert_eq!(snapshot(&mut screen)?, final_bytes);
        Ok(())
    }

    #[test]
    fn edit_font_substitution_and_scan_guidance_are_visible() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-notices.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-KEEP-11"]))?;
        let mut screen = edit_screen_with(&input);
        screen.edit.family = "Missing GUI Font Family".to_owned();
        screen.edit.edit_text = "SUB".to_owned();
        screen.edit.insert_text();
        assert!(
            screen
                .edit
                .notices
                .iter()
                .any(|notice| notice.contains("Missing GUI Font Family"))
        );
        render(&mut screen);
        assert!(!t(TextId::EDIT_SCAN_MESSAGE).trim().is_empty());
        assert!(!t(TextId::EDIT_OUTLINE_MESSAGE).trim().is_empty());
        Ok(())
    }

    #[test]
    #[allow(clippy::float_cmp, reason = "fixture geometry uses exact whole points")]
    fn edit_geometry_and_extraction_controls_work() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-geometry.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-KEEP-11", "EDIT-PAGE2-22"]))?;
        let mut screen = edit_screen_with(&input);
        screen.edit.geom_width = 400.0;
        screen.edit.geom_height = 300.0;
        screen.edit.margin = 20.0;
        screen.edit.rotation = 90;
        screen.edit.apply_geometry();
        let info = screen
            .edit
            .session()
            .ok_or("no session")?
            .document()
            .page_info(1)?;
        assert_eq!(info.rotation_degrees, 90);
        let media = info.media_box.ok_or("no media box")?;
        assert_eq!((media.width(), media.height()), (400.0, 300.0));
        screen.edit.orientation(true);
        assert_eq!(screen.edit.geom_width, 300.0);
        assert_eq!(screen.edit.geom_height, 400.0);

        let out = dir.path().join("editor-geometry-out.pdf");
        screen.edit.run_blocking(EditJobKind::SaveAs {
            path: out.clone(),
            overwrite: false,
        })?;
        let doc = mpdfu_engine::Document::open(&out, None)?;
        assert_eq!(doc.page_count(), 2);
        let pages = dir.path().join("editor-extracted.pdf");
        screen.edit.run_blocking(EditJobKind::ExtractPages {
            pages: vec![2],
            path: pages.clone(),
        })?;
        assert_eq!(mpdfu_engine::Document::open(&pages, None)?.page_count(), 1);
        Ok(())
    }

    #[test]
    fn edit_save_overwrite_requires_confirmation() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-save.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-TARGET-22"]))?;
        let before = std::fs::read(&input)?;
        let mut screen = edit_screen_with(&input);
        let id = edit_target_id(&screen, "EDIT-TARGET-22")?;
        screen.edit.selected = vec![id];
        screen.edit.edit_text = "OVERWRITTEN".to_owned();
        screen.edit.apply_text();
        assert_eq!(std::fs::read(&input)?, before);
        let copy = dir.path().join("editor-save-copy.pdf");
        screen.edit.run_blocking(EditJobKind::SaveAs {
            path: copy.clone(),
            overwrite: false,
        })?;
        assert!(contains_bytes(&std::fs::read(&input)?, "EDIT-TARGET-22"));
        assert!(contains_bytes(&std::fs::read(&copy)?, "OVERWRITTEN"));
        assert!(
            screen
                .edit
                .run_blocking(EditJobKind::Overwrite { confirmed: false })
                .is_err()
        );
        assert_eq!(std::fs::read(&input)?, before);
        screen
            .edit
            .run_blocking(EditJobKind::Overwrite { confirmed: true })?;
        assert!(contains_bytes(&std::fs::read(&input)?, "OVERWRITTEN"));
        Ok(())
    }

    #[test]
    fn edit_copy_paste_reaches_another_document_tab() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("editor-copy-a.pdf");
        let second = dir.path().join("editor-copy-b.pdf");
        std::fs::write(&first, text_pdf(&["COPY-SOURCE-66"]))?;
        std::fs::write(&second, text_pdf(&["PASTE-TARGET-77"]))?;
        let mut screen = edit_screen_with(&first);
        screen.edit.input = second.display().to_string();
        screen.edit.open();
        screen.edit.activate(&first.display().to_string());
        let id = edit_target_id(&screen, "COPY-SOURCE-66")?;
        screen.edit.selected = vec![id];
        screen.edit.copy();
        let first_before = snapshot(&mut screen)?;

        screen.edit.activate(&second.display().to_string());
        screen.edit.x = 20.0;
        screen.edit.y = 100.0;
        screen.edit.paste();
        let second_bytes = snapshot(&mut screen)?;
        assert!(contains_bytes(&second_bytes, "COPY-SOURCE-66"));
        assert!(contains_bytes(&second_bytes, "PASTE-TARGET-77"));

        screen.edit.activate(&first.display().to_string());
        assert_eq!(
            snapshot(&mut screen)?,
            first_before,
            "copy must not edit the source"
        );
        Ok(())
    }

    #[test]
    fn edit_workspace_matches_direct_domain_commands() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("editor-equivalence.pdf");
        std::fs::write(&input, text_pdf(&["EDIT-KEEP-11;EDIT-TARGET-22"]))?;
        let mut screen = edit_screen_with(&input);
        let id = edit_target_id(&screen, "EDIT-TARGET-22")?;
        screen.edit.selected = vec![id.clone()];
        screen.edit.edit_text = "EQUIVALENT-55".to_owned();
        screen.edit.apply_text();
        screen.edit.dx = 12.0;
        screen.edit.move_selected();
        let gui_bytes = snapshot(&mut screen)?;

        let mut session = mpdfu_editing::EditSession::open(&input, None)?;
        session.apply(&mpdfu_editing::EditCommand::EditText {
            page: 1,
            id: id.clone(),
            text: "EQUIVALENT-55".to_owned(),
            style: mpdfu_editing::TextStyle::new()
                .font(mpdfu_engine::FontRequest::new("Helvetica"))
                .size(12.0)
                .color([0.0, 0.0, 0.0]),
        })?;
        session.apply(&mpdfu_editing::EditCommand::Move {
            page: 1,
            ids: vec![id],
            dx: 12.0,
            dy: 0.0,
        })?;
        let domain_bytes = session.snapshot()?;
        assert_eq!(
            gui_bytes, domain_bytes,
            "GUI and domain commands must be equivalent"
        );
        Ok(())
    }
}
