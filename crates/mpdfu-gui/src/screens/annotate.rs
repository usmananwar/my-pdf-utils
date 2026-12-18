//! Annotation workspace hosted by the editing screen.
//!
//! The workspace owns interaction state only. All PDF objects come from
//! `mpdfu_editing::annotate` and `mpdfu_engine`; this module never draws into
//! a page content stream. Mouse placement is a convenience: every tool also
//! has numeric page/position/size fields so the whole workspace is reachable
//! with the keyboard and exposes AccessKit names.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_editing::annotate::{
    AnnotationDraft, AnnotationSession, AnnotationTool, StampMode, builtin_stamps,
    export_inventory, planned_output,
};
use mpdfu_engine::{
    AnnotationFilter, AnnotationId, AnnotationPatch, AnnotationRecord, AnnotationType, PageBox,
    PageInfo,
};
use mpdfu_runtime::command::{OperationContext, WriteOutcome};
use mpdfu_runtime::error::ErrorCategory;
use mpdfu_runtime::{MpdfuError, Result};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{Job, JobId, JobManager};

/// Shared slot filled by the permanent-whiteout worker.
type SharedApplyOutcome = Arc<Mutex<Option<Result<ApplyOutcome>>>>;

/// Result of a background permanent-whiteout run.
#[derive(Debug, Clone)]
struct ApplyOutcome {
    /// File the redacted document was written to (or planned).
    output: PathBuf,
    /// Pages whose content was rasterised.
    pages: Vec<u32>,
    /// Destructive-operation warnings.
    warnings: Vec<String>,
    /// Whether this was a dry run.
    planned: bool,
}

/// Stable label for one palette tool.
#[must_use]
pub const fn tool_label(tool: AnnotationTool) -> TextId {
    match tool {
        AnnotationTool::Note => TextId::ANNOT_TOOL_NOTE,
        AnnotationTool::Stamp => TextId::ANNOT_TOOL_STAMP,
        AnnotationTool::Highlight => TextId::ANNOT_TOOL_HIGHLIGHT,
        AnnotationTool::Underline => TextId::ANNOT_TOOL_UNDERLINE,
        AnnotationTool::StrikeOut => TextId::ANNOT_TOOL_STRIKETHROUGH,
        AnnotationTool::Pencil => TextId::ANNOT_TOOL_PENCIL,
        AnnotationTool::Rectangle => TextId::ANNOT_TOOL_RECTANGLE,
        AnnotationTool::Ellipse => TextId::ANNOT_TOOL_ELLIPSE,
        AnnotationTool::Line => TextId::ANNOT_TOOL_LINE,
        AnnotationTool::Arrow => TextId::ANNOT_TOOL_ARROW,
        AnnotationTool::Whiteout => TextId::ANNOT_TOOL_WHITEOUT,
    }
}

fn stamp_mode_label(mode: StampMode) -> TextId {
    match mode {
        StampMode::BuiltIn => TextId::ANNOT_STAMP_BUILTIN,
        StampMode::CustomText => TextId::ANNOT_STAMP_CUSTOM_TEXT,
        StampMode::CustomImage => TextId::ANNOT_STAMP_CUSTOM_IMAGE,
    }
}

fn kind_label(kind: AnnotationType) -> String {
    match kind {
        AnnotationType::Text => t(TextId::ANNOT_TOOL_NOTE),
        AnnotationType::Stamp => t(TextId::ANNOT_TOOL_STAMP),
        AnnotationType::Highlight => t(TextId::ANNOT_TOOL_HIGHLIGHT),
        AnnotationType::Underline => t(TextId::ANNOT_TOOL_UNDERLINE),
        AnnotationType::StrikeOut => t(TextId::ANNOT_TOOL_STRIKETHROUGH),
        AnnotationType::Ink => t(TextId::ANNOT_TOOL_PENCIL),
        AnnotationType::Square => t(TextId::ANNOT_TOOL_RECTANGLE),
        AnnotationType::Circle => t(TextId::ANNOT_TOOL_ELLIPSE),
        AnnotationType::Line | AnnotationType::Polygon | AnnotationType::Polyline => {
            t(TextId::ANNOT_TOOL_LINE)
        }
        AnnotationType::Whiteout => t(TextId::ANNOT_TOOL_WHITEOUT),
        AnnotationType::Other => t(TextId::COMMON_NONE),
    }
    .to_owned()
}

/// Bidirectional mapping between PDF page points and the displayed,
/// crop-aware and rotation-aware page image.
///
/// The engine renders the crop box (or media box) and applies `/Rotate`, so
/// the visible image is `view.width x view.height` in points. Normalised
/// display coordinates use `(u, v)` with `v` measured from the top, matching
/// egui's coordinate system.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PageView {
    /// Lower-left x of the visible page box.
    x1: f64,
    /// Lower-left y of the visible page box.
    y1: f64,
    /// Width of the visible page box before rotation.
    box_width: f64,
    /// Height of the visible page box before rotation.
    box_height: f64,
    /// Normalised clockwise rotation in degrees (0/90/180/270).
    rotation: i32,
}

impl PageView {
    /// Build the view from a page's effective geometry.
    #[must_use]
    fn from_info(info: &PageInfo) -> Self {
        let box_rect = info.crop_box.or(info.media_box).unwrap_or(PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: info.width_points,
            y2: info.height_points,
        });
        let rotation = info.rotation_degrees.rem_euclid(360);
        Self {
            x1: box_rect.x1,
            y1: box_rect.y1,
            box_width: box_rect.width().max(f64::MIN_POSITIVE),
            box_height: box_rect.height().max(f64::MIN_POSITIVE),
            rotation,
        }
    }

    /// Displayed width in points (swapped for quarter turns).
    #[must_use]
    const fn display_width(self) -> f64 {
        if self.rotation == 90 || self.rotation == 270 {
            self.box_height
        } else {
            self.box_width
        }
    }

    /// Displayed height in points (swapped for quarter turns).
    #[must_use]
    const fn display_height(self) -> f64 {
        if self.rotation == 90 || self.rotation == 270 {
            self.box_width
        } else {
            self.box_height
        }
    }

    /// PDF point to normalised display coordinates `(u, v_from_top)`.
    #[must_use]
    fn pdf_to_display(self, x: f64, y: f64) -> (f64, f64) {
        let local_x = (x - self.x1) / self.box_width;
        let local_y = (y - self.y1) / self.box_height;
        match self.rotation {
            90 => (local_y, local_x),
            180 => (1.0 - local_x, local_y),
            270 => (1.0 - local_y, 1.0 - local_x),
            _ => (local_x, 1.0 - local_y),
        }
    }

    /// Normalised display coordinates `(u, v_from_top)` to a PDF point.
    #[must_use]
    fn display_to_pdf(self, u: f64, v: f64) -> (f64, f64) {
        let (local_x, local_y) = match self.rotation {
            90 => (v, u),
            180 => (1.0 - u, v),
            270 => (1.0 - v, 1.0 - u),
            _ => (u, 1.0 - v),
        };
        (
            self.x1 + local_x * self.box_width,
            self.y1 + local_y * self.box_height,
        )
    }

    /// PDF rectangle to a normalised display rectangle `(u1, v1, u2, v2)`.
    #[must_use]
    fn rect_to_display(self, rect: PageBox) -> (f32, f32, f32, f32) {
        let corners = [
            (rect.x1, rect.y1),
            (rect.x2, rect.y1),
            (rect.x1, rect.y2),
            (rect.x2, rect.y2),
        ]
        .map(|(x, y)| self.pdf_to_display(x, y));
        let u1 = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let u2 = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max);
        let v1 = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let v2 = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::NEG_INFINITY, f64::max);
        // i18n-exempt: clippy allow reason, not UI copy.
        #[allow(
            clippy::cast_possible_truncation,
            reason = "normalised display bounds are finite"
        )]
        let (u1, u2, v1, v2) = (u1 as f32, u2 as f32, v1 as f32, v2 as f32);
        (u1, v1, u2, v2)
    }
}

fn non_empty_path(text: &str) -> Option<PathBuf> {
    if text.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(text.trim()))
    }
}

/// Raw fields of the annotation form.
#[derive(Clone, PartialEq)]
pub struct AnnotateForm {
    /// Input document path.
    pub input: String,
    /// Document password (empty = none).
    pub password: String,
    /// Selected tool.
    pub tool: AnnotationTool,
    /// Stamp source selector.
    pub stamp_mode: StampMode,
    /// Built-in stamp label index.
    pub builtin_index: usize,
    /// Author field.
    pub author: String,
    /// Annotation contents.
    pub contents: String,
    /// Stroke colour.
    pub color: [f64; 3],
    /// Fill colour.
    pub fill: [f64; 3],
    /// Opacity.
    pub opacity: f64,
    /// Stroke width.
    pub width: f64,
    /// Custom stamp text.
    pub stamp_text: String,
    /// Local stamp image path.
    pub image_path: String,
    /// Markup phrase.
    pub markup_text: String,
    /// Zero-based markup occurrence.
    pub occurrence: usize,
    /// Target page.
    pub page: u32,
    /// Placement x in points.
    pub x: f64,
    /// Placement y in points.
    pub y: f64,
    /// Placement width in points.
    pub w: f64,
    /// Placement height in points.
    pub h: f64,
    /// Sampled freehand path in PDF page coordinates, preserved from the
    /// mouse drag instead of being replaced by a synthetic diagonal.
    pub drag_points: Vec<(f64, f64)>,
    /// Explicit line start captured from a drag.
    pub line_start: Option<(f64, f64)>,
    /// Explicit line end captured from a drag.
    pub line_end: Option<(f64, f64)>,
    /// Editable X of the selected annotation.
    pub edit_x: f64,
    /// Editable Y of the selected annotation.
    pub edit_y: f64,
    /// Editable width of the selected annotation.
    pub edit_w: f64,
    /// Editable height of the selected annotation.
    pub edit_h: f64,
    /// Inventory kind filter index (0 = all).
    pub filter_kind: usize,
    /// Inventory page filter (0 = all).
    pub filter_page: u32,
    /// Inventory author filter.
    pub filter_author: String,
    /// Inventory text filter.
    pub filter_text: String,
    /// Editable contents of the selected annotation.
    pub edit_contents: String,
    /// Explicit destructive confirmation for permanent whiteout.
    pub confirmed: bool,
    /// Explicit output path (empty plans one next to the input).
    pub output: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
    /// Local inventory export path.
    pub export_path: String,
}

impl Default for AnnotateForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            password: String::new(),
            tool: AnnotationTool::Note,
            stamp_mode: StampMode::BuiltIn,
            builtin_index: 0,
            author: String::new(),
            contents: String::new(),
            color: [0.85, 0.2, 0.15],
            fill: [0.0, 0.0, 0.0],
            opacity: 1.0,
            width: 2.0,
            stamp_text: String::new(),
            image_path: String::new(),
            markup_text: String::new(),
            occurrence: 0,
            page: 1,
            x: 40.0,
            y: 300.0,
            w: 120.0,
            h: 24.0,
            drag_points: Vec::new(),
            line_start: None,
            line_end: None,
            edit_x: 0.0,
            edit_y: 0.0,
            edit_w: 0.0,
            edit_h: 0.0,
            filter_kind: 0,
            filter_page: 0,
            filter_author: String::new(),
            filter_text: String::new(),
            edit_contents: String::new(),
            confirmed: false,
            output: String::new(),
            overwrite: false,
            dry_run: false,
            export_path: String::new(),
        }
    }
}

impl std::fmt::Debug for AnnotateForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnnotateForm")
            .field("input", &self.input)
            .field("password", &"[redacted]")
            .field("tool", &self.tool)
            .field("page", &self.page)
            .field("confirmed", &self.confirmed)
            .finish_non_exhaustive()
    }
}

impl AnnotateForm {
    /// Build a draft from the current fields.
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::assigning_clones,
        reason = "a draft is populated field by field from the form state"
    )]
    #[must_use]
    pub fn draft(&self) -> AnnotationDraft {
        let rect = mpdfu_engine::PageBox {
            x1: self.x.min(self.x + self.w),
            y1: self.y.min(self.y + self.h),
            x2: self.x.max(self.x + self.w),
            y2: self.y.max(self.y + self.h),
        };
        // A freehand drag along one axis produces zero width or height;
        // inflate the bounds (never the sampled points) so the draft always
        // carries a rectangle with positive dimensions.
        let rect = if self.tool == AnnotationTool::Pencil {
            mpdfu_engine::inflate_to_minimum(rect, mpdfu_engine::MIN_ANNOTATION_EXTENT)
                .unwrap_or(rect)
        } else {
            rect
        };
        let mut draft = AnnotationDraft::new(self.tool, self.page, rect);
        draft.stamp_mode = self.stamp_mode;
        draft.builtin_stamp = builtin_stamps()
            .get(self.builtin_index)
            .copied()
            .unwrap_or("Draft")
            .to_owned();
        draft.author = self.author.clone();
        draft.contents = self.contents.clone();
        draft.color = self.color;
        draft.fill = self.fill;
        draft.opacity = self.opacity;
        draft.width = self.width;
        draft.stamp_text = self.stamp_text.clone();
        draft.image_path = non_empty_path(&self.image_path);
        draft.markup_text = self.markup_text.clone();
        draft.occurrence = self.occurrence;
        if matches!(self.tool, AnnotationTool::Line | AnnotationTool::Arrow) {
            if let (Some(start), Some(end)) = (self.line_start, self.line_end) {
                draft.line_endpoints = Some((start, end));
            }
        }
        if self.tool == AnnotationTool::Pencil {
            if self.drag_points.len() >= 2 {
                draft.strokes = vec![self.drag_points.clone()];
            } else if self.w > 0.0 && self.h > 0.0 {
                // Keyboard fallback when no mouse path was sampled.
                draft.strokes = vec![vec![
                    (self.x, self.y),
                    (self.x + self.w * 0.5, self.y + self.h * 0.5),
                    (self.x + self.w, self.y + self.h),
                ]];
            }
        }
        draft
    }

    /// Build the inventory filter from the current fields.
    #[must_use]
    pub fn filter(&self) -> AnnotationFilter {
        let mut filter = AnnotationFilter::new();
        if self.filter_kind > 0 {
            if let Some(tool) = AnnotationTool::all().get(self.filter_kind - 1) {
                filter = filter.with_kind(tool.kind());
            }
        }
        if self.filter_page > 0 {
            filter = filter.with_page(self.filter_page);
        }
        if !self.filter_author.trim().is_empty() {
            filter = filter.with_author(self.filter_author.trim());
        }
        if !self.filter_text.trim().is_empty() {
            filter = filter.with_text(self.filter_text.trim());
        }
        filter
    }

    /// Shared operation context from the output flags.
    #[must_use]
    pub fn context(&self) -> OperationContext {
        OperationContext {
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            ..OperationContext::new()
        }
    }

    /// Destination chosen by the user, or a deterministic planned name.
    ///
    /// # Errors
    /// Usage error when the input has no usable file name.
    pub fn output_path(&self) -> Result<PathBuf> {
        if !self.output.trim().is_empty() {
            return Ok(PathBuf::from(self.output.trim()));
        }
        if self.input.trim().is_empty() {
            return Err(MpdfuError::usage(t(TextId::ANNOT_NO_INPUT)));
        }
        planned_output(Path::new(self.input.trim()))
    }

    /// Value that changes whenever the page preview must be rebuilt.
    #[must_use]
    pub fn preview_key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.input.trim(),
            self.page,
            self.session_generation()
        )
    }

    fn session_generation(&self) -> u64 {
        // The workspace bumps this after every mutation so a fresh preview
        // shows annotation markers. Kept in the form to avoid a dependency on
        // the session inside a pure formatting helper.
        self.occurrence as u64
    }
}

/// All interaction state for the annotation workspace.
pub struct AnnotateWorkspace {
    /// Input and property fields.
    pub form: AnnotateForm,
    session: Option<AnnotationSession>,
    session_key: String,
    texture: Option<(u32, egui::TextureHandle, PageView)>,
    texture_key: String,
    zoom: f32,
    inventory: Vec<AnnotationRecord>,
    selected: Option<AnnotationId>,
    drag_start: Option<(f64, f64)>,
    drag_points: Vec<(f64, f64)>,
    status: Option<String>,
    error: Option<ErrorReport>,
    cancelled: bool,
    result: Option<String>,
    warnings: Vec<String>,
    job: Option<JobId>,
    shared: Option<SharedApplyOutcome>,
    export_status: Option<String>,
}

impl std::fmt::Debug for AnnotateWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnnotateWorkspace")
            .field("form", &self.form)
            .field("open", &self.session.is_some())
            .field("page", &self.form.page)
            .field("inventory", &self.inventory.len())
            .field("selected", &self.selected)
            .field("job", &self.job)
            .finish_non_exhaustive()
    }
}

impl Default for AnnotateWorkspace {
    fn default() -> Self {
        Self {
            form: AnnotateForm::default(),
            session: None,
            session_key: String::new(),
            texture: None,
            texture_key: String::new(),
            zoom: 1.0,
            inventory: Vec::new(),
            selected: None,
            drag_start: None,
            drag_points: Vec::new(),
            status: None,
            error: None,
            cancelled: false,
            result: None,
            warnings: Vec::new(),
            job: None,
            shared: None,
            export_status: None,
        }
    }
}

impl AnnotateWorkspace {
    /// Whether a document is open in this workspace.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.session.is_some()
    }

    /// Current inventory (after the last refresh or mutation).
    #[must_use]
    pub fn inventory(&self) -> &[AnnotationRecord] {
        &self.inventory
    }

    /// Currently selected annotation, if any.
    #[must_use]
    pub const fn selected(&self) -> Option<AnnotationId> {
        self.selected
    }

    /// Whether the session has an undoable unapplied edit.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(mpdfu_editing::AnnotationSession::can_undo)
    }

    /// Current status text, if any.
    #[must_use]
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Open the input document and build the initial inventory.
    pub fn open(&mut self) {
        if self.form.input.trim().is_empty() {
            self.error = Some(ErrorReport::from_error(
                &MpdfuError::usage(t(TextId::ANNOT_NO_INPUT)),
                t(TextId::ANNOT_INPUTS),
            ));
            return;
        }
        let path = PathBuf::from(self.form.input.trim());
        let password = if self.form.password.trim().is_empty() {
            None
        } else {
            Some(self.form.password.trim())
        };
        match AnnotationSession::open(&path, password) {
            Ok(session) => {
                if self.form.output.trim().is_empty() {
                    if let Ok(planned) = planned_output(&path) {
                        self.form.output = planned.to_string_lossy().into_owned();
                    }
                }
                self.session = Some(session);
                self.session_key = self.form.input.clone();
                self.texture = None;
                self.texture_key.clear();
                self.selected = None;
                self.error = None;
                self.cancelled = false;
                self.result = None;
                self.warnings.clear();
                self.refresh_inventory();
                self.status = Some(t(TextId::ANNOT_IDLE).to_owned());
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_INPUTS)));
            }
        }
    }

    fn refresh_inventory(&mut self) {
        let Some(session) = &self.session else {
            self.inventory.clear();
            return;
        };
        match session.inventory(&self.form.filter()) {
            Ok(records) => self.inventory = records,
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_INVENTORY)));
                self.inventory.clear();
            }
        }
        if self
            .selected
            .is_some_and(|id| !self.inventory.iter().any(|r| r.id == id))
        {
            self.selected = None;
            self.form.edit_contents.clear();
        }
    }

    /// Add the currently configured annotation.
    pub fn add(&mut self) {
        let Some(session) = self.session.as_mut() else {
            self.set_usage_error(TextId::ANNOT_NO_INPUT);
            return;
        };
        let mut draft = self.form.draft();
        if self.form.stamp_mode == StampMode::CustomImage {
            let Some(path) = non_empty_path(&self.form.image_path) else {
                self.set_usage_error(TextId::ANNOT_INVALID_PLACEMENT);
                return;
            };
            match std::fs::read(&path) {
                Ok(bytes) => draft.image_bytes = Some(bytes),
                Err(err) => {
                    self.error = Some(ErrorReport::from_error(
                        &MpdfuError::input_io(&path, &err),
                        t(TextId::ANNOT_IMAGE_PATH),
                    ));
                    return;
                }
            }
        }
        let label = kind_label(draft.tool.kind());
        let page = draft.page;
        match session.add(&draft) {
            Ok(id) => {
                // The engine stores the final rectangle (freehand bounds are
                // padded/inflated there), so the geometry fields must show
                // the stored values rather than the raw drag bounds.
                let stored = session
                    .annotation(id)
                    .ok()
                    .flatten()
                    .map_or(draft.rect, |record| record.rect);
                self.selected = Some(id);
                self.form.edit_contents = self.form.contents.clone();
                self.form.edit_x = stored.x1;
                self.form.edit_y = stored.y1;
                self.form.edit_w = stored.width();
                self.form.edit_h = stored.height();
                self.form.drag_points.clear();
                self.form.line_start = None;
                self.form.line_end = None;
                self.status = Some(t_args(
                    TextId::ANNOT_ADDED,
                    &[("kind", &label), ("page", &page.to_string())],
                ));
                self.error = None;
                self.refresh_inventory();
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_ADD)));
            }
        }
    }

    fn set_usage_error(&mut self, id: TextId) {
        self.error = Some(ErrorReport::from_error(
            &MpdfuError::usage(t(id)),
            t(TextId::ANNOT_STATUS),
        ));
    }

    /// Undo the most recent unapplied edit.
    pub fn undo(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.undo() {
            Ok(true) => {
                self.status = Some(t(TextId::ANNOT_UNDONE).to_owned());
                self.error = None;
                self.refresh_inventory();
            }
            Ok(false) => {}
            Err(error) => self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_UNDO))),
        }
    }

    /// Redo the most recently undone edit.
    pub fn redo(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.redo() {
            Ok(true) => {
                self.status = Some(t(TextId::ANNOT_REDONE).to_owned());
                self.error = None;
                self.refresh_inventory();
            }
            Ok(false) => {}
            Err(error) => self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_REDO))),
        }
    }

    /// Save the edited annotation contents of the selected row.
    pub fn save_edit(&mut self) {
        let Some(id) = self.selected else {
            return;
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let patch = AnnotationPatch::new().with_contents(self.form.edit_contents.clone());
        match session.edit(id, &patch) {
            Ok(()) => {
                self.status = Some(t(TextId::ANNOT_EDITED).to_owned());
                self.error = None;
                self.refresh_inventory();
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_SAVE_EDIT)));
            }
        }
    }

    /// Apply keyboard-entered move/resize values to the selected annotation.
    pub fn apply_geometry(&mut self) {
        let Some(id) = self.selected else {
            return;
        };
        let rect = PageBox {
            x1: self.form.edit_x,
            y1: self.form.edit_y,
            x2: self.form.edit_x + self.form.edit_w,
            y2: self.form.edit_y + self.form.edit_h,
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.retarget(id, rect) {
            Ok(()) => {
                self.status = Some(t(TextId::ANNOT_EDITED).to_owned());
                self.error = None;
                self.refresh_inventory();
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(
                    &error,
                    t(TextId::ANNOT_APPLY_GEOMETRY),
                ));
            }
        }
    }

    /// Delete the selected annotation (undoable).
    pub fn delete(&mut self) {
        let Some(id) = self.selected else {
            return;
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.delete(id) {
            Ok(()) => {
                self.selected = None;
                self.form.edit_contents.clear();
                self.status = Some(t(TextId::ANNOT_DELETED).to_owned());
                self.error = None;
                self.refresh_inventory();
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_DELETE)));
            }
        }
    }

    /// Save the current document to the planned output path.
    pub fn save(&mut self) {
        let Some(session) = self.session.as_mut() else {
            self.set_usage_error(TextId::ANNOT_NO_INPUT);
            return;
        };
        let output = match self.form.output_path() {
            Ok(path) => path,
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_OUTPUT)));
                return;
            }
        };
        let context = self.form.context();
        let shown = output.to_string_lossy().into_owned();
        match session.save(&output, &context) {
            Ok(outcome) => {
                let verb = if outcome == WriteOutcome::DryRunSkipped {
                    t(TextId::ANNOT_DRY_RUN)
                } else {
                    ""
                };
                self.status = Some(format!(
                    "{} {}",
                    t_args(TextId::ANNOT_SAVED, &[("path", &shown)]),
                    verb
                ));
                self.error = None;
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_OUTPUT)));
            }
        }
    }

    /// Export the current filtered inventory to a local CSV or JSON file.
    pub fn export(&mut self) {
        if self.form.export_path.trim().is_empty() {
            self.set_usage_error(TextId::ANNOT_EXPORT_PATH);
            return;
        }
        let path = PathBuf::from(self.form.export_path.trim());
        let shown = path.to_string_lossy().into_owned();
        match export_inventory(&self.inventory, &path) {
            Ok(()) => {
                self.export_status = Some(t_args(TextId::ANNOT_EXPORTED, &[("path", &shown)]));
                self.error = None;
            }
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_EXPORT)));
            }
        }
    }

    /// Start the destructive permanent-whiteout job after confirmation.
    pub fn start_whiteout(&mut self, jobs: &mut JobManager) {
        let Some(id) = self.selected else {
            self.set_usage_error(TextId::ANNOT_SELECTED);
            return;
        };
        if !self.form.confirmed {
            self.set_usage_error(TextId::ANNOT_WHITEOUT_CONFIRM);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            self.set_usage_error(TextId::ANNOT_NO_INPUT);
            return;
        };
        if session
            .annotation(id)
            .ok()
            .flatten()
            .is_none_or(|record| record.kind != AnnotationType::Whiteout)
        {
            self.set_usage_error(TextId::ANNOT_TOOL_WHITEOUT);
            return;
        }
        // The selected whiteout may exist only in the in-memory session.
        // Materialise the current document (unencrypted) for the worker so
        // both newly added and pre-existing annotations are applied.
        let working_bytes = match session.snapshot_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_JOB_LABEL)));
                return;
            }
        };
        let input = PathBuf::from(self.form.input.trim());
        let output = match self.form.output_path() {
            Ok(path) => path,
            Err(error) => {
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_OUTPUT)));
                return;
            }
        };
        let context = self.form.context();
        self.result = None;
        self.warnings.clear();
        self.cancelled = false;
        self.error = None;

        let shared: SharedApplyOutcome = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let job_id = jobs.spawn(t(TextId::ANNOT_JOB_LABEL), move |job_ctx| {
            job_ctx.progress(0, 3);
            let result = (|| -> Result<ApplyOutcome> {
                let mut document = mpdfu_engine::Document::open_from_bytes(&working_bytes, None)?;
                let record = document
                    .annotation(id)?
                    .ok_or_else(|| MpdfuError::usage(t(TextId::ANNOT_TOOL_WHITEOUT)))?;
                if record.kind != AnnotationType::Whiteout {
                    return Err(MpdfuError::usage(t(TextId::ANNOT_TOOL_WHITEOUT)));
                }
                job_ctx.progress(1, 3);
                if job_ctx.is_cancelled() {
                    return Err(MpdfuError::cancelled(t(TextId::ANNOT_JOB_LABEL)));
                }
                let summary = document.apply_whiteout_annotation(id, true)?;
                job_ctx.progress(2, 3);
                if job_ctx.is_cancelled() {
                    return Err(MpdfuError::cancelled(t(TextId::ANNOT_JOB_LABEL)));
                }
                context.ensure_output_not_input(&input, &output)?;
                context.ensure_output_writable(&output)?;
                let bytes = document.to_bytes()?;
                let written = context.write_output(&output, &bytes)?;
                Ok(ApplyOutcome {
                    output: output.clone(),
                    pages: summary.pages_redacted,
                    warnings: summary.warnings,
                    planned: written == WriteOutcome::DryRunSkipped,
                })
            })();
            let terminal = match &result {
                Ok(_) => 0,
                Err(error) if error.category() == ErrorCategory::Cancelled => 1,
                Err(error) => {
                    let detail = error.to_string();
                    if let Ok(mut guard) = worker_slot.lock() {
                        *guard = Some(result);
                    }
                    job_ctx.fail(detail);
                    return;
                }
            };
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(result);
            }
            match terminal {
                0 => job_ctx.succeed(),
                _ => job_ctx.cancelled(),
            }
        });
        self.shared = Some(shared);
        self.job = Some(job_id);
    }

    /// Poll and install a finished permanent-whiteout job.
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::assigning_clones,
        reason = "warnings are installed once from the worker outcome"
    )]
    pub fn poll(&mut self, jobs: &mut JobManager) {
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
        match result {
            Some(Ok(outcome)) => {
                self.cancelled = false;
                let base = t_args(
                    TextId::ANNOT_WHITEOUT_DONE,
                    &[("path", &outcome.output.to_string_lossy())],
                );
                let pages: Vec<String> = outcome.pages.iter().map(u32::to_string).collect();
                self.result = Some(format!("{base} {}", pages.join(", ")));
                self.warnings = outcome.warnings.clone();
                self.status = Some(t(TextId::ANNOT_WHITEOUT_DONE).to_owned());
                let reopen_from = if outcome.planned {
                    PathBuf::from(self.form.input.trim())
                } else {
                    outcome.output.clone()
                };
                if let Ok(session) = AnnotationSession::open(&reopen_from, None) {
                    self.session = Some(session);
                    self.texture = None;
                    self.texture_key.clear();
                    self.selected = None;
                    self.form.confirmed = false;
                    self.refresh_inventory();
                }
            }
            Some(Err(error)) if error.category() == ErrorCategory::Cancelled => {
                self.cancelled = true;
                self.error = None;
                self.status = Some(t(TextId::ANNOT_CANCELLED).to_owned());
            }
            Some(Err(error)) => {
                self.cancelled = false;
                self.error = Some(ErrorReport::from_error(&error, t(TextId::ANNOT_JOB_LABEL)));
            }
            None => {}
        }
    }

    /// Cancel a running permanent-whiteout job.
    pub fn request_cancel(&mut self, jobs: &mut JobManager) {
        if let Some(id) = self.job {
            jobs.request_cancel(id);
        }
    }

    /// Rebuild the page preview texture when its key changes.
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::assigning_clones,
        reason = "the preview key is stored once per recomputation"
    )]
    pub fn refresh_preview(&mut self, ctx: &egui::Context) {
        let key = self.form.preview_key();
        if key == self.texture_key && self.texture.is_some() {
            return;
        }
        self.texture_key = key.clone();
        self.texture = None;
        let Some(session) = &self.session else {
            return;
        };
        let document = session.document();
        let page = self.form.page;
        let Ok(info) = document.page_info(page) else {
            return;
        };
        let Ok(rendered) = document.render_page_at_dpi(page, 120.0) else {
            return;
        };
        let view = PageView::from_info(&info);
        self.texture = texture_from_render(ctx, &rendered).map(|handle| (page, handle, view));
    }

    /// Render the whole workspace.
    pub fn render(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, jobs: &mut JobManager) {
        self.poll(jobs);
        ui.label(t(TextId::ANNOT_SUBTITLE));

        ui.heading(t(TextId::ANNOT_INPUTS));
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_INPUT));
            let response = ui.text_edit_singleline(&mut self.form.input);
            crate::a11y::name_text(&response, t(TextId::ANNOT_INPUT));
            if ui.button(t(TextId::COMMON_OPEN)).clicked() {
                self.open();
            }
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_PASSWORD));
            let response = ui.text_edit_singleline(&mut self.form.password);
            crate::a11y::name_text(&response, t(TextId::ANNOT_PASSWORD));
        });

        ui.separator();
        self.render_palette(ui);
        self.render_properties(ui);
        self.render_placement(ui);
        ui.horizontal(|ui| {
            if ui.button(t(TextId::ANNOT_ADD)).clicked() {
                self.add();
            }
            if ui.button(t(TextId::ANNOT_UNDO)).clicked() {
                self.undo();
            }
            if ui.button(t(TextId::ANNOT_REDO)).clicked() {
                self.redo();
            }
        });

        ui.separator();
        ui.heading(t(TextId::ANNOT_CANVAS));
        ui.label(t(TextId::ANNOT_CANVAS_HINT));
        self.refresh_preview(ctx);
        self.render_preview(ui);

        ui.separator();
        self.render_inventory(ui);
        self.render_whiteout(ui, jobs);
        self.render_output(ui);
        self.render_status(ui);
        Self::render_help(ui);
    }

    fn render_palette(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::ANNOT_TOOL));
            for tool in AnnotationTool::all() {
                let label = t(tool_label(*tool)).to_owned();
                let selected = self.form.tool == *tool;
                let response = ui.selectable_value(&mut self.form.tool, *tool, label.clone());
                // Selectable labels carry no widget info of their own, so the
                // AccessKit tree gets the tool name explicitly here.
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        true,
                        selected,
                        label.clone(),
                    )
                });
            }
        });
    }

    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "the property fields and their accessible names form one coherent panel"
    )]
    fn render_properties(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_AUTHOR));
            let response = ui.text_edit_singleline(&mut self.form.author);
            let name = t(TextId::ANNOT_AUTHOR);
            let value = self.form.author.clone();
            response.widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                info.current_text_value = Some(value.clone());
                info
            });
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_CONTENTS));
            let response = ui.text_edit_singleline(&mut self.form.contents);
            let name = t(TextId::ANNOT_CONTENTS);
            let value = self.form.contents.clone();
            response.widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                info.current_text_value = Some(value.clone());
                info
            });
        });
        if self.form.tool == AnnotationTool::Stamp {
            ui.horizontal_wrapped(|ui| {
                ui.label(t(TextId::ANNOT_STAMP_MODE));
                for mode in [
                    StampMode::BuiltIn,
                    StampMode::CustomText,
                    StampMode::CustomImage,
                ] {
                    let label = t(stamp_mode_label(mode)).to_owned();
                    let selected = self.form.stamp_mode == mode;
                    let response =
                        ui.selectable_value(&mut self.form.stamp_mode, mode, label.clone());
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::SelectableLabel,
                            true,
                            selected,
                            label.clone(),
                        )
                    });
                }
            });
            match self.form.stamp_mode {
                StampMode::BuiltIn => {
                    ui.horizontal(|ui| {
                        ui.label(t(TextId::ANNOT_STAMP_LABEL));
                        let response = egui::ComboBox::from_id_salt("annot_stamp_builtin")
                            .selected_text(
                                builtin_stamps()
                                    .get(self.form.builtin_index)
                                    .copied()
                                    .unwrap_or("Draft")
                                    .to_owned(),
                            )
                            .show_ui(ui, |ui| {
                                for (index, label) in builtin_stamps().iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.form.builtin_index,
                                        index,
                                        *label,
                                    );
                                }
                            });
                        let name = t(TextId::ANNOT_STAMP_LABEL);
                        response.response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, name)
                        });
                    });
                }
                StampMode::CustomText => {
                    ui.horizontal(|ui| {
                        ui.label(t(TextId::ANNOT_STAMP_TEXT));
                        let response = ui.text_edit_singleline(&mut self.form.stamp_text);
                        let name = t(TextId::ANNOT_STAMP_TEXT);
                        let value = self.form.stamp_text.clone();
                        response.widget_info(|| {
                            let mut info =
                                egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                            info.current_text_value = Some(value.clone());
                            info
                        });
                    });
                }
                StampMode::CustomImage => {
                    ui.horizontal(|ui| {
                        ui.label(t(TextId::ANNOT_IMAGE_PATH));
                        let response = ui.text_edit_singleline(&mut self.form.image_path);
                        let name = t(TextId::ANNOT_IMAGE_PATH);
                        let value = self.form.image_path.clone();
                        response.widget_info(|| {
                            let mut info =
                                egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                            info.current_text_value = Some(value.clone());
                            info
                        });
                    });
                }
            }
        }
        if matches!(
            self.form.tool,
            AnnotationTool::Highlight | AnnotationTool::Underline | AnnotationTool::StrikeOut
        ) {
            ui.horizontal(|ui| {
                ui.label(t(TextId::ANNOT_MARKUP_TEXT));
                let response = ui.text_edit_singleline(&mut self.form.markup_text);
                let name = t(TextId::ANNOT_MARKUP_TEXT);
                let value = self.form.markup_text.clone();
                response.widget_info(|| {
                    let mut info =
                        egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                    info.current_text_value = Some(value.clone());
                    info
                });
            });
            ui.horizontal(|ui| {
                ui.label(t(TextId::ANNOT_OCCURRENCE));
                let response =
                    ui.add(egui::DragValue::new(&mut self.form.occurrence).range(0..=999));
                let name = t(TextId::ANNOT_OCCURRENCE);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name)
                });
            });
        }
        if self.form.tool != AnnotationTool::Whiteout {
            color_row(ui, t(TextId::ANNOT_COLOR), &mut self.form.color);
        }
        if matches!(
            self.form.tool,
            AnnotationTool::Rectangle | AnnotationTool::Ellipse
        ) {
            color_row(ui, t(TextId::ANNOT_FILL), &mut self.form.fill);
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_OPACITY));
            let response = ui.add(
                egui::DragValue::new(&mut self.form.opacity)
                    .speed(0.05)
                    .range(0.0..=1.0),
            );
            let name = t(TextId::ANNOT_OPACITY);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            ui.label(t(TextId::ANNOT_WIDTH));
            let response = ui.add(
                egui::DragValue::new(&mut self.form.width)
                    .speed(0.5)
                    .range(0.0..=100.0),
            );
            let name = t(TextId::ANNOT_WIDTH);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
        });
    }

    fn render_placement(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::ANNOT_PAGE));
            let response = ui.add(egui::DragValue::new(&mut self.form.page).range(1..=100_000));
            let name = t(TextId::ANNOT_PAGE);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            ui.label(t(TextId::ANNOT_X));
            let response = ui.add(egui::DragValue::new(&mut self.form.x).speed(1.0));
            let name = t(TextId::ANNOT_X);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            ui.label(t(TextId::ANNOT_Y));
            let response = ui.add(egui::DragValue::new(&mut self.form.y).speed(1.0));
            let name = t(TextId::ANNOT_Y);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            ui.label(t(TextId::ANNOT_W));
            let response = ui.add(
                egui::DragValue::new(&mut self.form.w)
                    .speed(1.0)
                    .range(0.0..=10_000.0),
            );
            let name = t(TextId::ANNOT_W);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            ui.label(t(TextId::ANNOT_H));
            let response = ui.add(
                egui::DragValue::new(&mut self.form.h)
                    .speed(1.0)
                    .range(0.0..=10_000.0),
            );
            let name = t(TextId::ANNOT_H);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            ui.label(t(TextId::ANNOT_ZOOM));
            let response = ui.add(
                egui::DragValue::new(&mut self.zoom)
                    .speed(0.1)
                    .range(0.25..=4.0),
            );
            let name = t(TextId::ANNOT_ZOOM);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
        });
    }

    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "preview coordinates are capped by the rendered page size"
    )]
    fn render_preview(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button(t(TextId::COMPARE_PAGE_PREV)).clicked() && self.form.page > 1 {
                self.form.page -= 1;
            }
            ui.label(t_args(
                TextId::COMPARE_PAGE_INDICATOR,
                &[
                    ("page", &self.form.page.to_string()),
                    ("total", &self.session_page_count().to_string()),
                ],
            ));
            if ui.button(t(TextId::COMPARE_PAGE_NEXT)).clicked()
                && self.form.page < self.session_page_count()
            {
                self.form.page += 1;
            }
        });
        let Some((_, handle, view)) = &self.texture else {
            ui.label(t(TextId::COMPARE_NO_PAGE_DATA));
            return;
        };
        let texture = handle.clone();
        let view = *view;
        let zoom = self.zoom;
        let page = self.form.page;
        let selected = self.selected;
        let markers: Vec<(PageBox, bool)> = self
            .inventory
            .iter()
            .filter(|record| record.page == page)
            .map(|record| (record.rect, selected == Some(record.id)))
            .collect();
        let size = texture.size();
        let page_size = egui::vec2(size[0] as f32 * zoom, size[1] as f32 * zoom);
        let (rect, response) = ui.allocate_exact_size(page_size, egui::Sense::click_and_drag());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Image, true, t(TextId::A11Y_ANNOT_PREVIEW))
        });
        let painter = ui.painter_at(rect);
        painter.image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        if view.display_width() > 0.0 && view.display_height() > 0.0 {
            for (box_rect, is_selected) in markers {
                let (u1, v1, u2, v2) = view.rect_to_display(box_rect);
                let marker = egui::Rect::from_min_max(
                    egui::pos2(
                        rect.left() + u1 * rect.width(),
                        rect.top() + v1 * rect.height(),
                    ),
                    egui::pos2(
                        rect.left() + u2 * rect.width(),
                        rect.top() + v2 * rect.height(),
                    ),
                );
                let color = if is_selected {
                    egui::Color32::from_rgb(40, 130, 240)
                } else {
                    egui::Color32::from_rgb(230, 170, 40)
                };
                painter.rect_stroke(
                    marker,
                    0.0,
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        let Some(position) = response.interact_pointer_pos() else {
            if response.drag_stopped() {
                self.finish_drag();
            }
            return;
        };
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let u = f64::from(position.x - rect.left()) / f64::from(rect.width());
        let v = f64::from(position.y - rect.top()) / f64::from(rect.height());
        let (page_x, page_y) = view.display_to_pdf(u, v);
        if response.drag_started() {
            self.drag_start = Some((page_x, page_y));
            self.drag_points = vec![(page_x, page_y)];
        }
        if response.dragged() {
            self.drag_points.push((page_x, page_y));
            return;
        }
        if response.clicked() || response.drag_stopped() {
            self.place_from_pointer(page_x, page_y);
        }
    }

    fn session_page_count(&self) -> u32 {
        self.session
            .as_ref()
            .map_or(1, |session| session.document().page_count())
    }

    fn finish_drag(&mut self) {
        self.drag_start = None;
        self.drag_points.clear();
    }

    fn place_from_pointer(&mut self, page_x: f64, page_y: f64) {
        let start = self.drag_start.unwrap_or((page_x, page_y));
        let tool = self.form.tool;
        let default_w = if tool == AnnotationTool::Note {
            24.0
        } else {
            120.0
        };
        let default_h = if tool == AnnotationTool::Note {
            24.0
        } else {
            28.0
        };
        if tool == AnnotationTool::Pencil && self.drag_points.len() >= 2 {
            let xs: Vec<f64> = self.drag_points.iter().map(|(x, _)| *x).collect();
            let ys: Vec<f64> = self.drag_points.iter().map(|(_, y)| *y).collect();
            let bounds = PageBox {
                x1: xs.iter().copied().fold(f64::INFINITY, f64::min),
                y1: ys.iter().copied().fold(f64::INFINITY, f64::min),
                x2: xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                y2: ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            };
            // A drag along one axis has zero width or height; inflate the
            // bounds to the documented minimum so move/resize later has a
            // positive denominator. The sampled points stay untouched.
            let bounds =
                mpdfu_engine::inflate_to_minimum(bounds, mpdfu_engine::MIN_ANNOTATION_EXTENT)
                    .unwrap_or(bounds);
            self.form.x = bounds.x1;
            self.form.y = bounds.y1;
            self.form.w = bounds.width();
            self.form.h = bounds.height();
            // Keep the sampled path so the Ink annotation stores the real
            // drag instead of a synthetic three-point diagonal.
            self.form.drag_points = self.drag_points.clone();
        } else if matches!(
            tool,
            AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::Line
                | AnnotationTool::Arrow
                | AnnotationTool::Whiteout
        ) && self.drag_start.is_some()
        {
            self.form.x = start.0.min(page_x);
            self.form.y = start.1.min(page_y);
            self.form.w = (page_x - start.0).abs().max(2.0);
            self.form.h = (page_y - start.1).abs().max(2.0);
            if matches!(tool, AnnotationTool::Line | AnnotationTool::Arrow) {
                self.form.line_start = Some(start);
                self.form.line_end = Some((page_x, page_y));
            }
        } else {
            self.form.x = page_x;
            self.form.y = page_y;
            self.form.w = default_w;
            self.form.h = default_h;
        }
        self.drag_start = None;
        self.drag_points.clear();
        // Mark the placement as ready; the user confirms with Add so keyboard
        // users can fine-tune the numeric fields before committing.
        self.status = Some(t(TextId::ANNOT_CANVAS_HINT).to_owned());
    }

    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "the filter controls and review list are one coherent panel"
    )]
    fn render_inventory(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::ANNOT_INVENTORY));
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::ANNOT_FILTER_KIND));
            let mut kind = self.form.filter_kind;
            let combo = egui::ComboBox::from_id_salt("annot_filter_kind")
                .selected_text(if kind == 0 {
                    t(TextId::COMMON_NONE).to_owned()
                } else {
                    AnnotationTool::all().get(kind - 1).map_or_else(
                        || t(TextId::COMMON_NONE).to_owned(),
                        |tool| t(tool_label(*tool)).to_owned(),
                    )
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut kind, 0, t(TextId::COMMON_NONE));
                    for (index, tool) in AnnotationTool::all().iter().enumerate() {
                        ui.selectable_value(&mut kind, index + 1, t(tool_label(*tool)));
                    }
                });
            let name = t(TextId::ANNOT_FILTER_KIND);
            combo
                .response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, name));
            if kind != self.form.filter_kind {
                self.form.filter_kind = kind;
                self.refresh_inventory();
            }
            ui.label(t(TextId::ANNOT_FILTER_PAGE));
            let mut page = self.form.filter_page;
            let response = ui.add(egui::DragValue::new(&mut page).range(0..=100_000));
            let name = t(TextId::ANNOT_FILTER_PAGE);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            if page != self.form.filter_page {
                self.form.filter_page = page;
                self.refresh_inventory();
            }
            ui.label(t(TextId::ANNOT_FILTER_AUTHOR));
            let response = ui.text_edit_singleline(&mut self.form.filter_author);
            let name = t(TextId::ANNOT_FILTER_AUTHOR);
            let value = self.form.filter_author.clone();
            response.widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                info.current_text_value = Some(value.clone());
                info
            });
            if response.changed() {
                self.refresh_inventory();
            }
            ui.label(t(TextId::ANNOT_FILTER_TEXT));
            let response = ui.text_edit_singleline(&mut self.form.filter_text);
            let name = t(TextId::ANNOT_FILTER_TEXT);
            let value = self.form.filter_text.clone();
            response.widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                info.current_text_value = Some(value.clone());
                info
            });
            if response.changed() {
                self.refresh_inventory();
            }
            if ui.button(t(TextId::COMMON_CLEAR)).clicked() {
                self.form.filter_page = 0;
                self.form.filter_kind = 0;
                self.form.filter_author.clear();
                self.form.filter_text.clear();
                self.refresh_inventory();
            }
        });

        ui.heading(t(TextId::ANNOT_LIST_HEADING));
        if self.inventory.is_empty() {
            ui.label(t(TextId::ANNOT_EMPTY));
            return;
        }
        let records = self.inventory.clone();
        // The scroll area is the inventory widget: it (and its rows) get one
        // stable accessible name so assistive tech can find the list.
        let list = ui.scope(|ui| {
            egui::ScrollArea::vertical()
                .id_salt("annot_inventory")
                .max_height(220.0)
                .show(ui, |ui| {
                    for record in &records {
                        let author = record.author.clone().unwrap_or_default();
                        let date = record.modified.clone().unwrap_or_default();
                        let label = t_args(
                            TextId::ANNOT_ENTRY,
                            &[
                                ("kind", &kind_label(record.kind)),
                                ("page", &record.page.to_string()),
                                ("author", &author),
                                ("date", &date),
                                ("summary", &record.summary),
                            ],
                        );
                        ui.horizontal_wrapped(|ui| {
                            let row = ui.selectable_label(self.selected == Some(record.id), &label);
                            let selected = self.selected == Some(record.id);
                            row.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::SelectableLabel,
                                    true,
                                    selected,
                                    label.clone(),
                                )
                            });
                            if row.clicked() {
                                self.selected = Some(record.id);
                                self.form.edit_contents =
                                    record.contents.clone().unwrap_or_default();
                                self.form.edit_x = record.rect.x1;
                                self.form.edit_y = record.rect.y1;
                                self.form.edit_w = record.rect.width();
                                self.form.edit_h = record.rect.height();
                            }
                            if ui.button(t(TextId::ANNOT_JUMP)).clicked() {
                                self.form.page = record.page;
                                self.form.filter_page = record.page;
                                self.refresh_inventory();
                            }
                        });
                    }
                });
        });
        list.response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Other, true, t(TextId::A11Y_ANNOT_LIST))
        });
        if let Some(id) = self.selected {
            if let Some(record) = self.inventory.iter().find(|record| record.id == id) {
                ui.label(t_args(
                    TextId::ANNOT_SELECTED,
                    &[("summary", &record.summary)],
                ));
            }
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_EDIT_CONTENTS));
            let response = ui.text_edit_singleline(&mut self.form.edit_contents);
            let name = t(TextId::ANNOT_EDIT_CONTENTS);
            let value = self.form.edit_contents.clone();
            response.widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, name);
                info.current_text_value = Some(value.clone());
                info
            });
            if ui.button(t(TextId::ANNOT_SAVE_EDIT)).clicked() {
                self.save_edit();
            }
            if ui.button(t(TextId::ANNOT_DELETE)).clicked() {
                self.delete();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(t(TextId::ANNOT_GEOMETRY));
            let response = ui.add(egui::DragValue::new(&mut self.form.edit_x).speed(1.0));
            let name = t(TextId::ANNOT_X);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            let response = ui.add(egui::DragValue::new(&mut self.form.edit_y).speed(1.0));
            let name = t(TextId::ANNOT_Y);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            let response = ui.add(
                egui::DragValue::new(&mut self.form.edit_w)
                    .speed(1.0)
                    .range(0.0..=10_000.0),
            );
            let name = t(TextId::ANNOT_W);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            let response = ui.add(
                egui::DragValue::new(&mut self.form.edit_h)
                    .speed(1.0)
                    .range(0.0..=10_000.0),
            );
            let name = t(TextId::ANNOT_H);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name));
            if ui.button(t(TextId::ANNOT_APPLY_GEOMETRY)).clicked() {
                self.apply_geometry();
            }
        });
    }

    fn render_whiteout(&mut self, ui: &mut egui::Ui, jobs: &mut JobManager) {
        ui.separator();
        ui.checkbox(&mut self.form.confirmed, t(TextId::ANNOT_WHITEOUT_CONFIRM));
        ui.label(t(TextId::ANNOT_WHITEOUT_CONSEQUENCE));
        ui.horizontal(|ui| {
            if ui.button(t(TextId::ANNOT_APPLY_WHITEOUT)).clicked() {
                self.start_whiteout(jobs);
            }
            if self.job.is_some() && ui.button(t(TextId::COMMON_CANCEL)).clicked() {
                self.request_cancel(jobs);
            }
        });
    }

    fn render_output(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_OUTPUT));
            let response = ui.text_edit_singleline(&mut self.form.output);
            crate::a11y::name_text(&response, t(TextId::ANNOT_OUTPUT));
        });
        ui.checkbox(&mut self.form.overwrite, t(TextId::ANNOT_OVERWRITE));
        ui.checkbox(&mut self.form.dry_run, t(TextId::ANNOT_DRY_RUN));
        if ui.button(t(TextId::COMMON_SAVE)).clicked() {
            self.save();
        }
        ui.horizontal(|ui| {
            ui.label(t(TextId::ANNOT_EXPORT_PATH));
            let response = ui.text_edit_singleline(&mut self.form.export_path);
            crate::a11y::name_text(&response, t(TextId::ANNOT_EXPORT_PATH));
            if ui.button(t(TextId::ANNOT_EXPORT)).clicked() {
                self.export();
            }
        });
        if let Some(status) = &self.export_status {
            ui.label(status);
        }
    }

    fn render_status(&self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::ANNOT_STATUS));
        ui.label(
            self.status
                .as_deref()
                .unwrap_or_else(|| t(TextId::ANNOT_IDLE)),
        );
        if self.cancelled {
            ui.label(t(TextId::ANNOT_CANCELLED));
        }
        if let Some(result) = &self.result {
            ui.heading(t(TextId::ANNOT_RESULT));
            ui.label(result);
        }
        if !self.warnings.is_empty() {
            ui.heading(t(TextId::ANNOT_WARNINGS));
            for warning in &self.warnings {
                ui.label(warning);
            }
        }
        if let Some(error) = &self.error {
            ui.label(error.headline());
            ui.label(&error.next_action);
        }
    }

    fn render_help(ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::ANNOT_HELP_TITLE));
        ui.label(t(TextId::ANNOT_HELP_BODY));
        ui.label(t(TextId::ANNOT_HELP_LIMITS));
    }
}

// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "render sizes are capped far below f32's exact integer range"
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
    Some(ctx.load_texture("annotate_preview", image, egui::TextureOptions::LINEAR))
}

fn color_row(ui: &mut egui::Ui, label: &str, color: &mut [f64; 3]) {
    ui.horizontal(|ui| {
        ui.label(label);
        for (index, component) in color.iter_mut().enumerate() {
            let suffix = match index {
                0 => "R",
                1 => "G",
                _ => "B",
            };
            let response = ui.add(
                egui::DragValue::new(component)
                    .speed(0.05)
                    .range(0.0..=1.0)
                    .prefix(format!("{suffix} ")),
            );
            let name = format!("{label} {suffix}");
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, name.clone())
            });
        }
    });
}

impl AnnotateWorkspace {
    #[cfg(test)]
    fn annotation_exists(&self, id: AnnotationId) -> Option<AnnotationRecord> {
        self.session
            .as_ref()
            .and_then(|session| session.annotation(id).ok().flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpdfu_editing::annotate::InventoryFormat;
    use mpdfu_engine::PageBox;

    fn stub_page_pdf(pages: u32) -> Vec<u8> {
        let mut objects: Vec<(u32, String)> = Vec::new();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        let ids: Vec<u32> = (0..pages).map(|index| 3 + index * 2).collect();
        let kids: Vec<String> = ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages
            ),
        ));
        for id in &ids {
            let stream = "BT /F1 12 Tf 1 0 0 1 40 300 Tm (Annotate me) Tj ET\n";
            objects.push((*id, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents {} 0 R /Resources << /Font << /F1 {} 0 R >> >> >>", id + 1, id + 1)));
            objects.push((
                id + 1,
                format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
            ));
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (number, body) in &objects {
            offsets.push((*number, out.len()));
            out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref = out.len();
        let size = objects.iter().map(|(n, _)| *n).max().unwrap_or(0) + 1;
        out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for number in 1..size {
            let offset = offsets
                .iter()
                .find(|(n, _)| *n == number)
                .map_or(0, |(_, o)| *o);
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    type GuiTestResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    fn workspace() -> GuiTestResult<(tempfile::TempDir, AnnotateWorkspace)> {
        workspace_with_pages(2)
    }

    fn single_page_workspace() -> GuiTestResult<(tempfile::TempDir, AnnotateWorkspace)> {
        workspace_with_pages(1)
    }

    fn workspace_with_pages(pages: u32) -> GuiTestResult<(tempfile::TempDir, AnnotateWorkspace)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sample.pdf");
        std::fs::write(&path, stub_page_pdf(pages))?;
        let mut workspace = AnnotateWorkspace::default();
        workspace.form.input = path.to_string_lossy().into_owned();
        workspace.open();
        Ok((dir, workspace))
    }

    #[test]
    fn every_tool_renders_and_produces_a_draft() {
        for tool in AnnotationTool::all() {
            let form = AnnotateForm {
                tool: *tool,
                markup_text: "Annotate me".to_owned(),
                stamp_text: "Custom".to_owned(),
                ..AnnotateForm::default()
            };
            let draft = form.draft();
            assert_eq!(draft.tool, *tool);
            assert_eq!(draft.spec().kind, tool.kind());
        }
    }

    #[test]
    fn open_add_filter_edit_delete_undo_redo_through_workspace() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        assert!(workspace.is_open());
        assert!(workspace.inventory().is_empty());

        workspace.form.tool = AnnotationTool::Note;
        workspace.form.author = "Tester".to_owned();
        workspace.form.contents = "First note".to_owned();
        workspace.add();
        assert_eq!(workspace.inventory().len(), 1);
        let id = workspace.selected().ok_or("no selection")?;

        workspace.form.filter_author = "Tes".to_owned();
        workspace.refresh_inventory();
        assert_eq!(workspace.inventory().len(), 1);
        workspace.form.filter_author = "nobody".to_owned();
        workspace.refresh_inventory();
        assert!(workspace.inventory().is_empty());
        workspace.form.filter_author.clear();
        workspace.refresh_inventory();
        workspace.selected = Some(workspace.inventory()[0].id);

        workspace.form.edit_contents = "Edited note".to_owned();
        workspace.save_edit();
        assert_eq!(
            workspace.inventory()[0].contents.as_deref(),
            Some("Edited note")
        );
        workspace.undo();
        assert_eq!(
            workspace.inventory()[0].contents.as_deref(),
            Some("First note")
        );
        workspace.redo();
        workspace.delete();
        assert!(workspace.inventory().is_empty());
        assert!(workspace.annotation_exists(id).is_none());
        workspace.undo();
        assert_eq!(workspace.inventory().len(), 1);
        Ok(())
    }

    #[test]
    fn markup_tool_anchors_to_page_text() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        workspace.form.tool = AnnotationTool::Highlight;
        workspace.form.markup_text = "Annotate me".to_owned();
        workspace.add();
        assert_eq!(workspace.inventory().len(), 1);
        let record = &workspace.inventory()[0];
        assert_eq!(record.kind, AnnotationType::Highlight);
        assert_eq!(record.quad_points.len(), 4);
        Ok(())
    }

    #[test]
    fn whiteout_confirmation_is_required_and_export_is_local() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        workspace.form.tool = AnnotationTool::Whiteout;
        workspace.add();
        let id = workspace.selected().ok_or("no selection")?;
        assert!(!workspace.form.confirmed);
        // Confirmation is checked in start_whiteout before any job is spawned.
        let mut jobs = JobManager::new();
        workspace.start_whiteout(&mut jobs);
        assert!(workspace.job.is_none());
        assert!(workspace.error.is_some());

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inventory.json");
        workspace.form.export_path = path.to_string_lossy().into_owned();
        workspace.export();
        assert!(path.exists());
        assert_eq!(InventoryFormat::from_path(&path)?, InventoryFormat::Json);
        let _ = id;
        Ok(())
    }

    #[test]
    fn numeric_placement_alternative_is_keyboard_accessible() {
        let form = AnnotateForm {
            page: 2,
            x: 10.0,
            y: 20.0,
            w: 30.0,
            h: 40.0,
            ..AnnotateForm::default()
        };
        let draft = form.draft();
        assert_eq!(draft.page, 2);
        assert_eq!(
            draft.rect,
            PageBox {
                x1: 10.0,
                y1: 20.0,
                x2: 40.0,
                y2: 60.0
            }
        );
    }

    fn wait_for_whiteout(workspace: &mut AnnotateWorkspace, jobs: &mut JobManager) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while workspace.job.is_some() && std::time::Instant::now() < deadline {
            workspace.poll(jobs);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn assert_whiteout_output(path: &Path) -> GuiTestResult<()> {
        let bytes = std::fs::read(path)?;
        let needle = "Annotate me";
        assert!(
            find_bytes(&bytes, needle.as_bytes()).is_none(),
            "sentinel survived as ASCII"
        );
        let utf16: Vec<u8> = needle.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert!(
            find_bytes(&bytes, &utf16).is_none(),
            "sentinel survived as UTF-16"
        );
        let document = mpdfu_engine::Document::open(path, None)?;
        assert!(
            document
                .annotation_inventory(&AnnotationFilter::new())?
                .is_empty()
        );
        let rendered = document.render_page_at_dpi(1, 72.0)?;
        let index = (100usize * rendered.width_px as usize + 100) * 4;
        assert!(index + 2 < rendered.rgba8.len());
        assert!(rendered.rgba8[index] < 16 && rendered.rgba8[index + 1] < 16);
        Ok(())
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || needle.len() > haystack.len() {
            return None;
        }
        haystack
            .windows(needle.len())
            .position(|part| part == needle)
    }

    #[test]
    fn permanent_whiteout_applies_a_newly_added_unsaved_annotation() -> GuiTestResult<()> {
        let (dir, mut workspace) = single_page_workspace()?;
        workspace.form.tool = AnnotationTool::Whiteout;
        workspace.form.x = 30.0;
        workspace.form.y = 280.0;
        workspace.form.w = 160.0;
        workspace.form.h = 40.0;
        workspace.add();
        assert!(workspace.selected().is_some(), "whiteout must be selected");
        assert_eq!(workspace.inventory().len(), 1);
        let output = dir.path().join("whiteout-new.pdf");
        workspace.form.output = output.to_string_lossy().into_owned();
        workspace.form.confirmed = true;
        let mut jobs = JobManager::new();
        workspace.start_whiteout(&mut jobs);
        assert!(workspace.job.is_some());
        wait_for_whiteout(&mut workspace, &mut jobs);
        assert!(workspace.job.is_none());
        assert!(
            workspace.error.is_none(),
            "apply failed: {:?}",
            workspace.error
        );
        assert!(output.exists());
        assert_whiteout_output(&output)?;
        assert!(
            !workspace.can_undo(),
            "destructive apply clears undo history"
        );
        Ok(())
    }

    #[test]
    fn permanent_whiteout_applies_a_pre_existing_unapplied_annotation() -> GuiTestResult<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.pdf");
        std::fs::write(&source, stub_page_pdf(1))?;
        let mut session = AnnotationSession::open(&source, None)?;
        session.add(&AnnotationDraft::new(
            AnnotationTool::Whiteout,
            1,
            PageBox {
                x1: 30.0,
                y1: 280.0,
                x2: 190.0,
                y2: 320.0,
            },
        ))?;
        let prepared = dir.path().join("prepared.pdf");
        session.save(&prepared, &mpdfu_runtime::OperationContext::new())?;

        let mut workspace = AnnotateWorkspace::default();
        workspace.form.input = prepared.to_string_lossy().into_owned();
        workspace.open();
        assert_eq!(workspace.inventory().len(), 1);
        workspace.selected = Some(workspace.inventory()[0].id);
        let output = dir.path().join("whiteout-existing.pdf");
        workspace.form.output = output.to_string_lossy().into_owned();
        workspace.form.confirmed = true;
        let mut jobs = JobManager::new();
        workspace.start_whiteout(&mut jobs);
        wait_for_whiteout(&mut workspace, &mut jobs);
        assert!(
            workspace.error.is_none(),
            "apply failed: {:?}",
            workspace.error
        );
        assert_whiteout_output(&output)?;
        Ok(())
    }

    #[test]
    fn freehand_drag_stores_every_sampled_point() -> GuiTestResult<()> {
        let (dir, mut workspace) = workspace()?;
        let samples = vec![(20.0, 300.0), (45.0, 335.0), (72.0, 312.0), (110.0, 350.0)];
        workspace.form.tool = AnnotationTool::Pencil;
        workspace.form.drag_points = samples.clone();
        workspace.form.x = 20.0;
        workspace.form.y = 300.0;
        workspace.form.w = 90.0;
        workspace.form.h = 50.0;
        workspace.add();
        let id = workspace.selected().ok_or("ink not selected")?;
        let record = workspace.annotation_exists(id).ok_or("ink missing")?;
        assert_eq!(record.kind, AnnotationType::Ink);
        assert_eq!(record.ink_points.len(), 1);
        assert_eq!(record.ink_points[0].len(), samples.len());
        for (stored, sample) in record.ink_points[0].iter().zip(samples.iter()) {
            assert!((stored.0 - sample.0).abs() < 0.01);
            assert!((stored.1 - sample.1).abs() < 0.01);
        }
        let output = dir.path().join("ink.pdf");
        workspace.form.output = output.to_string_lossy().into_owned();
        workspace.save();
        let document = mpdfu_engine::Document::open(&output, None)?;
        let reopened = document
            .annotation_inventory(&AnnotationFilter::new())?
            .into_iter()
            .next()
            .ok_or("ink lost on save")?;
        assert_eq!(reopened.ink_points[0].len(), samples.len());
        Ok(())
    }

    #[test]
    fn page_view_round_trips_crop_and_every_rotation() {
        for rotation in [0, 90, 180, 270] {
            let info = PageInfo {
                page_number: 1,
                media_box: Some(PageBox {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 300.0,
                    y2: 400.0,
                }),
                crop_box: Some(PageBox {
                    x1: 50.0,
                    y1: 60.0,
                    x2: 250.0,
                    y2: 260.0,
                }),
                rotation_degrees: rotation,
                width_points: 200.0,
                height_points: 200.0,
                annotation_count: 0,
            };
            let view = PageView::from_info(&info);
            assert!((view.display_width() - info.width_points).abs() < 0.001);
            assert!((view.display_height() - info.height_points).abs() < 0.001);
            for point in [(50.0, 60.0), (150.0, 160.0), (250.0, 260.0), (90.0, 210.0)] {
                let (u, v) = view.pdf_to_display(point.0, point.1);
                let (x, y) = view.display_to_pdf(u, v);
                assert!((x - point.0).abs() < 0.001 && (y - point.1).abs() < 0.001);
            }
            let center = view.pdf_to_display(150.0, 160.0);
            assert!((center.0 - 0.5).abs() < 0.001 && (center.1 - 0.5).abs() < 0.001);
            let corner = view.pdf_to_display(50.0, 60.0);
            let expected = match rotation {
                0 => (0.0, 1.0),
                90 => (0.0, 0.0),
                180 => (1.0, 0.0),
                _ => (1.0, 1.0),
            };
            assert!((corner.0 - expected.0).abs() < 0.001 && (corner.1 - expected.1).abs() < 0.001);
        }
    }

    #[test]
    fn move_resize_updates_rect_and_line_geometry() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        workspace.form.tool = AnnotationTool::Arrow;
        workspace.form.x = 20.0;
        workspace.form.y = 280.0;
        workspace.form.w = 100.0;
        workspace.form.h = 40.0;
        workspace.form.line_start = Some((20.0, 280.0));
        workspace.form.line_end = Some((120.0, 320.0));
        workspace.add();
        let id = workspace.selected().ok_or("arrow not selected")?;
        let before = workspace.annotation_exists(id).ok_or("arrow missing")?;
        assert_eq!(before.line_endpoints.len(), 2);
        workspace.form.edit_x = 60.0;
        workspace.form.edit_y = 300.0;
        workspace.form.edit_w = 80.0;
        workspace.form.edit_h = 60.0;
        workspace.apply_geometry();
        let after = workspace.annotation_exists(id).ok_or("arrow lost")?;
        assert_eq!(
            after.rect,
            PageBox {
                x1: 60.0,
                y1: 300.0,
                x2: 140.0,
                y2: 360.0
            }
        );
        assert_eq!(after.line_endpoints.len(), 2);
        assert!(
            after
                .line_endpoints
                .iter()
                .any(|(x, y)| *x > 100.0 && *y > 320.0)
        );
        assert!(after.has_appearance);
        Ok(())
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one regression walks straight drags through add, move, save, and reopen"
    )]
    fn degenerate_freehand_drags_create_positive_bounds_and_retarget() -> GuiTestResult<()> {
        let (dir, mut workspace) = workspace()?;

        // Perfectly horizontal drag: the raw bounds have zero height.
        let horizontal = vec![(20.0, 300.0), (60.0, 300.0), (110.0, 300.0)];
        workspace.form.tool = AnnotationTool::Pencil;
        workspace.drag_points = horizontal.clone();
        workspace.place_from_pointer(110.0, 300.0);
        assert!(
            workspace.form.w > 0.0 && workspace.form.h > 0.0,
            "a straight drag must still produce positive bounds, got {}x{}",
            workspace.form.w,
            workspace.form.h
        );
        assert_eq!(
            workspace.form.drag_points, horizontal,
            "the sampled points must be preserved"
        );
        workspace.add();
        assert!(
            workspace.error.is_none(),
            "add failed: {:?}",
            workspace.error
        );
        let id = workspace.selected().ok_or("ink not selected")?;
        let record = workspace.annotation_exists(id).ok_or("ink missing")?;
        assert_eq!(record.kind, AnnotationType::Ink);
        assert!(
            record.rect.width() > 0.0 && record.rect.height() > 0.0,
            "stored /Rect must have positive dimensions, got {:?}",
            record.rect
        );
        assert!(
            workspace.form.edit_w > 0.0 && workspace.form.edit_h > 0.0,
            "the geometry fields must show the stored positive size"
        );
        assert_eq!(record.ink_points.len(), 1);
        for (stored, sample) in record.ink_points[0].iter().zip(horizontal.iter()) {
            assert!((stored.0 - sample.0).abs() < 0.01);
            assert!((stored.1 - sample.1).abs() < 0.01);
        }

        // Move and resize through the keyboard geometry fields.
        workspace.form.edit_x = 50.0;
        workspace.form.edit_y = 200.0;
        workspace.form.edit_w = 90.0;
        workspace.form.edit_h = 40.0;
        workspace.apply_geometry();
        assert!(
            workspace.error.is_none(),
            "retarget failed: {:?}",
            workspace.error
        );
        let moved = workspace.annotation_exists(id).ok_or("ink lost")?;
        assert_eq!(
            moved.rect,
            PageBox {
                x1: 50.0,
                y1: 200.0,
                x2: 140.0,
                y2: 240.0
            }
        );
        assert_eq!(moved.ink_points.len(), 1);
        let ys: Vec<f64> = moved.ink_points[0].iter().map(|(_, y)| *y).collect();
        let first_y = ys.first().copied().ok_or("stroke lost its points")?;
        assert!(
            ys.iter()
                .all(|y| y.is_finite() && (y - first_y).abs() < 1.0e-6),
            "a horizontal stroke must stay finite and collinear after a move"
        );
        assert!(
            moved.ink_points.iter().flatten().all(|(x, y)| x.is_finite()
                && y.is_finite()
                && *x >= 49.9
                && *x <= 140.1
                && *y >= 199.9
                && *y <= 240.1),
            "mapped points must land inside the target rectangle"
        );

        // Save, reopen, and check the raw file for non-finite numbers.
        let output = dir.path().join("straight-gui.pdf");
        workspace.form.output = output.to_string_lossy().into_owned();
        workspace.save();
        assert!(
            workspace.error.is_none(),
            "save failed: {:?}",
            workspace.error
        );
        let bytes = std::fs::read(&output)?;
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("NaN"), "the saved file must not contain NaN");
        assert!(
            !text.contains("Infinity"),
            "the saved file must not contain infinity"
        );
        let document = mpdfu_engine::Document::open(&output, None)?;
        let reopened = document
            .annotation_inventory(&AnnotationFilter::new())?
            .into_iter()
            .next()
            .ok_or("ink lost on save")?;
        assert!(reopened.rect.width() > 0.0 && reopened.rect.height() > 0.0);
        assert!(
            reopened
                .ink_points
                .iter()
                .flatten()
                .all(|(x, y)| x.is_finite() && y.is_finite())
        );
        let rendered = document.render_page_at_dpi(1, 72.0)?;
        assert!(!rendered.rgba8.is_empty(), "the saved file must render");

        // Perfectly vertical drag in the same workspace.
        let vertical = vec![(150.0, 100.0), (150.0, 180.0), (150.0, 260.0)];
        workspace.drag_points = vertical.clone();
        workspace.place_from_pointer(150.0, 260.0);
        assert!(
            workspace.form.w > 0.0 && workspace.form.h > 0.0,
            "a straight drag must still produce positive bounds, got {}x{}",
            workspace.form.w,
            workspace.form.h
        );
        assert_eq!(workspace.form.drag_points, vertical);
        workspace.add();
        assert!(
            workspace.error.is_none(),
            "vertical add failed: {:?}",
            workspace.error
        );
        let vertical_id = workspace.selected().ok_or("vertical ink not selected")?;
        let record = workspace
            .annotation_exists(vertical_id)
            .ok_or("vertical ink missing")?;
        assert!(
            record.rect.width() > 0.0 && record.rect.height() > 0.0,
            "stored /Rect must have positive dimensions, got {:?}",
            record.rect
        );
        let xs: Vec<f64> = record.ink_points[0].iter().map(|(x, _)| *x).collect();
        let first_x = xs.first().copied().ok_or("stroke lost its points")?;
        assert!(
            xs.iter()
                .all(|x| x.is_finite() && (x - first_x).abs() < 1.0e-6),
            "a vertical stroke must stay finite and collinear"
        );
        workspace.form.edit_x = 30.0;
        workspace.form.edit_y = 50.0;
        workspace.form.edit_w = 80.0;
        workspace.form.edit_h = 90.0;
        workspace.apply_geometry();
        assert!(
            workspace.error.is_none(),
            "vertical retarget failed: {:?}",
            workspace.error
        );
        let moved = workspace
            .annotation_exists(vertical_id)
            .ok_or("vertical ink lost")?;
        assert_eq!(
            moved.rect,
            PageBox {
                x1: 30.0,
                y1: 50.0,
                x2: 110.0,
                y2: 140.0
            }
        );
        let xs: Vec<f64> = moved.ink_points[0].iter().map(|(x, _)| *x).collect();
        let first_x = xs.first().copied().ok_or("stroke lost its points")?;
        assert!(
            xs.iter()
                .all(|x| x.is_finite() && (x - first_x).abs() < 1.0e-6),
            "a vertical stroke must stay finite and collinear after a move"
        );
        Ok(())
    }

    /// Nodes of one complete AccessKit tree plus every accessible name that
    /// held keyboard focus during the run.
    type AccessKitSnapshot = (
        Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
        Vec<String>,
    );

    /// Run the annotate workspace headlessly with AccessKit enabled and
    /// return the final tree plus every name that received keyboard focus.
    fn accesskit_frames(workspace: &mut AnnotateWorkspace, steps: usize) -> AccessKitSnapshot {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut jobs = JobManager::new();
        let mut focused_names = Vec::new();
        let mut nodes = Vec::new();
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
                    workspace.render(ui, ctx, &mut jobs);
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
        (nodes, focused_names)
    }

    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts accessible names, roles, and focus traversal"
    )]
    fn annotate_controls_are_keyboard_reachable_and_named() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        // The bundle must provide the labels, not the raw keys.
        for tool in AnnotationTool::all() {
            let id = tool_label(*tool);
            assert_ne!(t(id), id.key(), "tool label must come from the bundle");
        }
        assert_eq!(
            t(TextId::A11Y_ANNOT_PREVIEW),
            "Page preview with annotation markers"
        );
        assert_eq!(t(TextId::A11Y_ANNOT_LIST), "Annotation inventory list");
        assert!(t(TextId::ANNOT_APPLY_WHITEOUT).contains("permanently"));
        // One row so the inventory list widget exists.
        workspace.form.tool = AnnotationTool::Note;
        workspace.form.contents = "Row".to_owned();
        workspace.add();
        assert!(
            workspace.error.is_none(),
            "add failed: {:?}",
            workspace.error
        );
        assert_eq!(workspace.inventory().len(), 1);
        let record = &workspace.inventory()[0];
        let author = record.author.clone().unwrap_or_default();
        let date = record.modified.clone().unwrap_or_default();
        let entry_label = t_args(
            TextId::ANNOT_ENTRY,
            &[
                ("kind", &kind_label(record.kind)),
                ("page", &record.page.to_string()),
                ("author", &author),
                ("date", &date),
                ("summary", &record.summary),
            ],
        );

        let (nodes, focused_names) = accesskit_frames(&mut workspace, 140);
        let names: Vec<&str> = nodes.iter().filter_map(|(_, node)| node.label()).collect();
        let has_name = |name: &str| names.contains(&name);
        let role_of = |name: &str| {
            nodes
                .iter()
                .find(|(_, node)| node.label() == Some(name))
                .map(|(_, node)| node.role())
        };

        // The inventory widget carries the label the bundle defines for it.
        assert!(
            has_name(t(TextId::A11Y_ANNOT_LIST)),
            "the inventory list must expose its accessible name; nodes: {names:?}"
        );
        // The preview is an image with its accessible name.
        assert_eq!(
            role_of(t(TextId::A11Y_ANNOT_PREVIEW)),
            Some(egui::accesskit::Role::Image),
            "the preview must be an image node with its accessible name"
        );
        // Geometry fields are named X/Y/Width/Height in both the placement
        // row and the inventory move/resize row.
        for label in [
            t(TextId::ANNOT_X),
            t(TextId::ANNOT_Y),
            t(TextId::ANNOT_W),
            t(TextId::ANNOT_H),
        ] {
            let spinbuttons = nodes
                .iter()
                .filter(|(_, node)| node.label() == Some(label))
                .filter(|(_, node)| node.role() == egui::accesskit::Role::SpinButton)
                .count();
            assert!(
                spinbuttons >= 2,
                "expected placement and move/resize spin buttons named {label}, \
                 got {spinbuttons}; nodes: {names:?}"
            );
        }
        // Tool selector: every tool button is named.
        for tool in AnnotationTool::all() {
            let label = t(tool_label(*tool));
            assert_eq!(
                role_of(label),
                Some(egui::accesskit::Role::Button),
                "tool {label} must be a named button"
            );
        }
        // Author, contents, and the inventory filters.
        for label in [
            t(TextId::ANNOT_AUTHOR),
            t(TextId::ANNOT_CONTENTS),
            t(TextId::ANNOT_FILTER_TEXT),
        ] {
            assert_eq!(
                role_of(label),
                Some(egui::accesskit::Role::TextInput),
                "field {label} must be a named text input"
            );
        }
        assert_eq!(
            role_of(t(TextId::ANNOT_FILTER_KIND)),
            Some(egui::accesskit::Role::ComboBox),
            "the type filter must be a named combo box"
        );
        // Key action buttons.
        for label in [
            t(TextId::ANNOT_ADD),
            t(TextId::ANNOT_APPLY_GEOMETRY),
            t(TextId::ANNOT_SAVE_EDIT),
            t(TextId::ANNOT_DELETE),
            t(TextId::COMMON_SAVE),
            t(TextId::ANNOT_JUMP),
        ] {
            assert_eq!(
                role_of(label),
                Some(egui::accesskit::Role::Button),
                "button {label} must expose its accessible name"
            );
        }
        // The inventory row itself is a named, selectable entry.
        assert!(
            has_name(&entry_label),
            "the inventory row must expose its accessible name; nodes: {names:?}"
        );

        // Focus traversal reaches the preview, the inventory row, the tool
        // selector, a geometry field, and the add button.
        let distinct: std::collections::BTreeSet<&str> =
            focused_names.iter().map(String::as_str).collect();
        let reached = |name: &str| distinct.contains(name);
        assert!(
            reached(t(TextId::A11Y_ANNOT_PREVIEW)),
            "Tab must reach the preview; focused: {focused_names:?}"
        );
        assert!(
            reached(&entry_label),
            "Tab must reach the inventory row; focused: {focused_names:?}"
        );
        assert!(
            reached(t(TextId::ANNOT_ADD)),
            "Tab must reach the add button; focused: {focused_names:?}"
        );
        assert!(
            reached(t(tool_label(AnnotationTool::Pencil))) || reached(t(TextId::ANNOT_X)),
            "Tab must reach the tool selector or a geometry field; focused: {focused_names:?}"
        );
        assert!(
            distinct.len() >= 5,
            "Tab must move focus across many annotate controls; focused: {distinct:?}"
        );

        // Markup-specific fields are named when a markup tool is active.
        workspace.form.tool = AnnotationTool::Highlight;
        let (markup_nodes, _) = accesskit_frames(&mut workspace, 3);
        let markup_names: Vec<&str> = markup_nodes
            .iter()
            .filter_map(|(_, node)| node.label())
            .collect();
        assert!(
            markup_names.contains(&t(TextId::ANNOT_MARKUP_TEXT)),
            "the markup phrase field must expose its accessible name; nodes: {markup_names:?}"
        );
        assert!(
            markup_names.contains(&t(TextId::ANNOT_OCCURRENCE)),
            "the occurrence field must expose its accessible name; nodes: {markup_names:?}"
        );
        Ok(())
    }

    /// One labelled control of the headless AccessKit tree.
    #[derive(Debug)]
    struct Control {
        name: String,
        role: egui::accesskit::Role,
        toggled: Option<egui::accesskit::Toggled>,
    }

    /// Every labelled control after a few deterministic headless frames.
    fn accessible_controls(workspace: &mut AnnotateWorkspace, steps: usize) -> Vec<Control> {
        let (nodes, _) = accesskit_frames(workspace, steps);
        nodes
            .into_iter()
            .filter_map(|(_, node)| {
                Some(Control {
                    name: node.label()?.to_owned(),
                    role: node.role(),
                    toggled: node.toggled(),
                })
            })
            .collect()
    }

    fn assert_named_role(
        controls: &[Control],
        name: &str,
        role: egui::accesskit::Role,
        what: &str,
    ) {
        assert!(
            controls
                .iter()
                .any(|control| control.name == name && control.role == role),
            "{what} must expose {name:?} as {role:?}; controls: {controls:?}"
        );
    }

    fn assert_absent(controls: &[Control], name: &str, what: &str) {
        assert!(
            controls.iter().all(|control| control.name != name),
            "{what} must not expose {name:?}; controls: {controls:?}"
        );
    }

    /// The selected state comes from the workspace's own `widget_info`, so a
    /// removed label or selection flag fails here even when egui would still
    /// publish the widget's text.
    fn assert_toggled(
        controls: &[Control],
        name: &str,
        toggled: egui::accesskit::Toggled,
        what: &str,
    ) {
        assert!(
            controls
                .iter()
                .any(|control| { control.name == name && control.toggled == Some(toggled) }),
            "{what} must expose {name:?} as {toggled:?}; controls: {controls:?}"
        );
    }

    fn assert_spinbutton(controls: &[Control], name: &str, what: &str) {
        assert_named_role(controls, name, egui::accesskit::Role::SpinButton, what);
    }

    fn assert_text_input(controls: &[Control], name: &str, what: &str) {
        assert_named_role(controls, name, egui::accesskit::Role::TextInput, what);
    }

    fn assert_button(controls: &[Control], name: &str, what: &str) {
        assert_named_role(controls, name, egui::accesskit::Role::Button, what);
    }

    fn assert_check_box(controls: &[Control], name: &str, what: &str) {
        assert_named_role(controls, name, egui::accesskit::Role::CheckBox, what);
    }

    fn assert_combo_box(controls: &[Control], name: &str, what: &str) {
        assert_named_role(controls, name, egui::accesskit::Role::ComboBox, what);
    }

    fn channel_names(label: &str) -> Vec<String> {
        ["R", "G", "B"]
            .iter()
            .map(|suffix| format!("{label} {suffix}"))
            .collect()
    }

    /// Every conditional annotate control keeps its accessible name and role:
    /// the stamp modes and their inputs, the colour rows, opacity/width,
    /// page/zoom, the edit and geometry rows, the inventory filters, and the
    /// action buttons and checkboxes.
    // i18n-exempt: clippy allow reason, not UI copy.
    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts the accessible names of every conditional annotate control"
    )]
    fn stamp_modes_and_conditional_controls_expose_accessible_names() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        // One inventory row so the edit, geometry, jump, and delete controls
        // are on screen.
        workspace.form.tool = AnnotationTool::Note;
        workspace.form.contents = "Row".to_owned();
        workspace.add();
        assert!(
            workspace.error.is_none(),
            "add failed: {:?}",
            workspace.error
        );
        assert_eq!(workspace.inventory().len(), 1);
        let record = &workspace.inventory()[0];
        let entry_label = t_args(
            TextId::ANNOT_ENTRY,
            &[
                ("kind", &kind_label(record.kind)),
                ("page", &record.page.to_string()),
                ("author", &record.author.clone().unwrap_or_default()),
                ("date", &record.modified.clone().unwrap_or_default()),
                ("summary", &record.summary),
            ],
        );

        // Always-visible placement, property, filter, and action controls.
        let note = accessible_controls(&mut workspace, 2);
        for label in [
            t(TextId::ANNOT_PAGE),
            t(TextId::ANNOT_ZOOM),
            t(TextId::ANNOT_OPACITY),
            t(TextId::ANNOT_WIDTH),
            t(TextId::ANNOT_FILTER_PAGE),
        ] {
            assert_spinbutton(&note, label, "the placement/filter row");
        }
        for label in [
            t(TextId::ANNOT_AUTHOR),
            t(TextId::ANNOT_CONTENTS),
            t(TextId::ANNOT_EDIT_CONTENTS),
            t(TextId::ANNOT_FILTER_AUTHOR),
        ] {
            assert_text_input(&note, label, "the property/filter row");
        }
        for label in [
            t(TextId::ANNOT_UNDO),
            t(TextId::ANNOT_REDO),
            t(TextId::COMMON_CLEAR),
            t(TextId::ANNOT_EXPORT),
            t(TextId::ANNOT_APPLY_WHITEOUT),
            t(TextId::COMPARE_PAGE_PREV),
            t(TextId::COMPARE_PAGE_NEXT),
        ] {
            assert_button(&note, label, "the annotate action row");
        }
        for label in [
            t(TextId::ANNOT_WHITEOUT_CONFIRM),
            t(TextId::ANNOT_OVERWRITE),
            t(TextId::ANNOT_DRY_RUN),
        ] {
            assert_check_box(&note, label, "the confirmation/output row");
        }
        // The colour row is named per channel, not just by its heading.
        for channel in channel_names(t(TextId::ANNOT_COLOR)) {
            assert_spinbutton(&note, &channel, "the colour row");
        }
        assert_absent(&note, &format!("{} R", t(TextId::ANNOT_FILL)), "a note");
        // The selected tool and the selected inventory row publish their
        // selection through the workspace's own widget info.
        assert_toggled(
            &note,
            t(tool_label(AnnotationTool::Note)),
            egui::accesskit::Toggled::True,
            "the tool palette",
        );
        assert_toggled(
            &note,
            &entry_label,
            egui::accesskit::Toggled::True,
            "the inventory list",
        );

        // Stamp tool: all three modes and the built-in label selector.
        workspace.form.tool = AnnotationTool::Stamp;
        workspace.form.stamp_mode = StampMode::BuiltIn;
        let built_in = accessible_controls(&mut workspace, 2);
        for mode in [
            StampMode::BuiltIn,
            StampMode::CustomText,
            StampMode::CustomImage,
        ] {
            assert_button(
                &built_in,
                t(stamp_mode_label(mode)),
                "the stamp mode selector",
            );
        }
        assert_toggled(
            &built_in,
            t(stamp_mode_label(StampMode::BuiltIn)),
            egui::accesskit::Toggled::True,
            "the stamp mode selector",
        );
        assert_toggled(
            &built_in,
            t(stamp_mode_label(StampMode::CustomText)),
            egui::accesskit::Toggled::False,
            "the stamp mode selector",
        );
        assert_toggled(
            &built_in,
            t(stamp_mode_label(StampMode::CustomImage)),
            egui::accesskit::Toggled::False,
            "the stamp mode selector",
        );
        assert_toggled(
            &built_in,
            t(tool_label(AnnotationTool::Stamp)),
            egui::accesskit::Toggled::True,
            "the tool palette",
        );
        assert_combo_box(
            &built_in,
            t(TextId::ANNOT_STAMP_LABEL),
            "the built-in stamp row",
        );
        assert_absent(
            &built_in,
            t(TextId::ANNOT_STAMP_TEXT),
            "the built-in stamp row",
        );
        assert_absent(
            &built_in,
            t(TextId::ANNOT_IMAGE_PATH),
            "the built-in stamp row",
        );

        // Custom text stamps swap in their own field.
        workspace.form.stamp_mode = StampMode::CustomText;
        let custom_text = accessible_controls(&mut workspace, 2);
        assert_text_input(
            &custom_text,
            t(TextId::ANNOT_STAMP_TEXT),
            "the custom text stamp row",
        );
        assert_toggled(
            &custom_text,
            t(stamp_mode_label(StampMode::CustomText)),
            egui::accesskit::Toggled::True,
            "the stamp mode selector",
        );
        assert_absent(
            &custom_text,
            t(TextId::ANNOT_STAMP_LABEL),
            "the custom text stamp row",
        );
        assert_absent(
            &custom_text,
            t(TextId::ANNOT_IMAGE_PATH),
            "the custom text stamp row",
        );

        // Custom image stamps swap in the local path field.
        workspace.form.stamp_mode = StampMode::CustomImage;
        let custom_image = accessible_controls(&mut workspace, 2);
        assert_text_input(
            &custom_image,
            t(TextId::ANNOT_IMAGE_PATH),
            "the custom image stamp row",
        );
        assert_absent(
            &custom_image,
            t(TextId::ANNOT_STAMP_LABEL),
            "the custom image stamp row",
        );
        assert_absent(
            &custom_image,
            t(TextId::ANNOT_STAMP_TEXT),
            "the custom image stamp row",
        );

        // Shapes add the fill colour row next to the stroke colour row.
        workspace.form.tool = AnnotationTool::Rectangle;
        let shape = accessible_controls(&mut workspace, 2);
        for channel in channel_names(t(TextId::ANNOT_COLOR)) {
            assert_spinbutton(&shape, &channel, "the shape colour row");
        }
        for channel in channel_names(t(TextId::ANNOT_FILL)) {
            assert_spinbutton(&shape, &channel, "the shape fill row");
        }
        assert_absent(&shape, t(TextId::ANNOT_STAMP_TEXT), "the shape row");

        // Whiteout hides both colour rows entirely.
        workspace.form.tool = AnnotationTool::Whiteout;
        let whiteout = accessible_controls(&mut workspace, 2);
        for channel in channel_names(t(TextId::ANNOT_COLOR)) {
            assert_absent(&whiteout, &channel, "the whiteout row");
        }
        for channel in channel_names(t(TextId::ANNOT_FILL)) {
            assert_absent(&whiteout, &channel, "the whiteout row");
        }
        assert_check_box(
            &whiteout,
            t(TextId::ANNOT_WHITEOUT_CONFIRM),
            "the whiteout row",
        );
        Ok(())
    }

    /// Geometry that is positive in `f64` but collapses at PDF real (`f32`)
    /// precision is rejected by every placement path instead of being stored
    /// as a zero-width `/Rect`.
    #[test]
    fn sub_precision_geometry_is_rejected_and_leaves_the_annotation_intact() -> GuiTestResult<()> {
        let (_dir, mut workspace) = workspace()?;
        workspace.form.tool = AnnotationTool::Rectangle;
        workspace.form.x = 1.0;
        workspace.form.y = 100.0;
        workspace.form.w = 120.0;
        workspace.form.h = 40.0;
        workspace.add();
        assert!(
            workspace.error.is_none(),
            "add failed: {:?}",
            workspace.error
        );
        let id = workspace.selected().ok_or("no selection")?;
        let before = workspace
            .annotation_exists(id)
            .ok_or("square missing")?
            .rect;
        assert!(before.width() > 0.0);

        // Move/resize: a width that collapses once written as a PDF real.
        workspace.form.edit_x = 1.0;
        workspace.form.edit_y = 100.0;
        workspace.form.edit_w = f64::EPSILON;
        workspace.form.edit_h = 40.0;
        workspace.apply_geometry();
        assert!(
            workspace.error.is_some(),
            "sub-precision geometry must be rejected"
        );
        assert_eq!(
            workspace.annotation_exists(id).map(|record| record.rect),
            Some(before),
            "a rejected move/resize must leave the stored rectangle untouched"
        );

        // Placement: the same collapse writes no annotation at all.
        let count = workspace.inventory().len();
        workspace.form.x = 1.0;
        workspace.form.y = 100.0;
        workspace.form.w = f64::EPSILON;
        workspace.form.h = 40.0;
        workspace.add();
        assert!(
            workspace.error.is_some(),
            "a sub-precision placement must be rejected"
        );
        assert_eq!(workspace.inventory().len(), count);
        Ok(())
    }
}
