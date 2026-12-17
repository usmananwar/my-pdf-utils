//! Standard PDF annotation authoring, editing, and inventory.
//!
//! Every object created here is a real PDF annotation dictionary listed in a
//! page's `/Annots` array, with a normal appearance stream where a viewer
//! needs one. Nothing is drawn into the page content stream: annotations stay
//! removable and editable until a whiteout is explicitly made permanent, at
//! which point [`Document::apply_whiteout_annotation`] routes through the
//! true-redaction pipeline in [`crate::redact`].
//!
//! Text markup is best effort. Anchors come from the engine's literal text
//! search, which understands simple `Tj`/`TJ`/`'`/`"` operators, assumes a
//! WinAnsi-compatible encoding, and ignores text inside form `XObject`s or
//! glyphs shaped by complex fonts. Rotated, outlined, or subset-encoded text
//! may produce an approximate (or no) anchor; the caller gets an actionable
//! error rather than a silently misplaced annotation.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::{MpdfuError, Result};
use serde::Serialize;

use crate::document::{
    add_object_checked, box_from_array, dict_name, float_value, resolve, resolved_array_owned,
    text_value,
};
use crate::form_appearance::{appearance_stream, name, number_text, text_object};
use crate::model::PageBox;
use crate::redact::{RedactionSummary, apply_permanent_whiteout};

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Smallest extent (points) an annotation rectangle keeps on either axis.
///
/// A perfectly horizontal or vertical freehand drag yields bounds with zero
/// height or width. Such bounds are inflated symmetrically around their
/// centre to this minimum so `/Rect` always carries a positive width and
/// height and later move/resize math has a safe denominator. The stroke
/// points themselves are never moved by the inflation.
pub const MIN_ANNOTATION_EXTENT: f64 = 1.0;

/// Grow `rect` along each axis until the span is at least `minimum` points,
/// keeping the centre fixed. Stroke points are unaffected: only the bounds
/// widen. A perfectly horizontal or vertical freehand drag therefore still
/// produces a rectangle with positive width and height.
///
/// Returns `None` when any coordinate or resulting span is not finite (or
/// when a span is negative, i.e. an inverted box), so callers report a
/// usage error instead of writing a non-finite `/Rect`. Zero spans are
/// allowed: they are exactly the degenerate case this function repairs.
#[must_use]
pub fn inflate_to_minimum(rect: PageBox, minimum: f64) -> Option<PageBox> {
    if !minimum.is_finite() || minimum <= 0.0 {
        return None;
    }
    let width = rect.x2 - rect.x1;
    let height = rect.y2 - rect.y1;
    if !rect.x1.is_finite()
        || !rect.y1.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width < 0.0
        || height < 0.0
    {
        return None;
    }
    let grow = |low: f64, span: f64| {
        if span >= minimum {
            (low, span)
        } else {
            let centre = low + span / 2.0;
            let half = minimum / 2.0;
            (centre - half, minimum)
        }
    };
    let (x1, width) = grow(rect.x1, width);
    let (y1, height) = grow(rect.y1, height);
    Some(PageBox {
        x1,
        y1,
        x2: x1 + width,
        y2: y1 + height,
    })
}

/// A target rectangle that is safe to serialise: finite in `f64`, still
/// finite when written as a PDF real (`f32`), and with a positive width and
/// height that **survives** that conversion.
///
/// PDF numbers are 32-bit floats, so a box that is still positive in `f64`
/// can collapse into a zero-width `/Rect` once both endpoints are rounded
/// (`1.0` and `1.0000000000000002` are distinct in `f64` but both serialise
/// as `1.0`). Every write path therefore compares the endpoints the way the
/// file stores them: endpoints that only differ below `f32` precision are
/// rejected instead of being written as a degenerate rectangle.
///
/// # Errors
/// Usage error when the rectangle is non-finite, too large for a PDF real,
/// degenerate in `f64`, or collapses at PDF real precision.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "PDF real objects are 32-bit floats by definition"
)]
fn checked_target_rect(rect: PageBox) -> Result<PageBox> {
    let storable = [rect.x1, rect.y1, rect.x2, rect.y2]
        .iter()
        .all(|value| value.is_finite() && (*value as f32).is_finite());
    if !storable || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return Err(usage(
            "annotation rectangle must be finite with a positive width and height",
        ));
    }
    if (rect.x1 as f32) >= (rect.x2 as f32) || (rect.y1 as f32) >= (rect.y2 as f32) {
        return Err(usage(
            "annotation rectangle must keep a positive width and height at PDF real precision",
        ));
    }
    Ok(rect)
}

/// The `(origin, scale)` pair that maps one axis of stored annotation
/// geometry into a target rectangle.
///
/// A degenerate source span (zero, inverted, or non-finite) falls back to
/// translation instead of dividing by zero: the source origin is kept with a
/// scale of `1.0`, or the target origin is used when the source origin is
/// not finite either. This keeps `/Rect`, `/InkList`, `/QuadPoints`,
/// `/Vertices`, `/L` and the appearance stream free of NaN and infinity.
fn axis_mapping(source: f64, source_span: f64, target: f64, target_span: f64) -> (f64, f64) {
    if source.is_finite() && source_span.is_finite() && source_span > 0.0 {
        let scale = target_span / source_span;
        if scale.is_finite() && scale > 0.0 {
            return (source, scale);
        }
    }
    if source.is_finite() && source_span.is_finite() {
        (source, 1.0)
    } else {
        (target, 1.0)
    }
}

/// The value written for a mapped coordinate: the number itself when it
/// survives the PDF real (`f32`) conversion, otherwise `fallback`.
///
/// This is the last guard before `/Rect`, `/InkList`, `/QuadPoints`,
/// `/Vertices`, `/L` and the appearance stream are written, so no NaN or
/// infinity can reach the file.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "PDF real objects are 32-bit floats by definition"
)]
fn pdf_real_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && (value as f32).is_finite() {
        value
    } else {
        fallback
    }
}

/// The kind of annotation stored in a PDF, including the whiteout marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum AnnotationType {
    /// Sticky note (`/Text`).
    Text,
    /// Rubber stamp (`/Stamp`), built-in or custom.
    Stamp,
    /// Text highlight (`/Highlight`).
    Highlight,
    /// Text underline (`/Underline`).
    Underline,
    /// Text strikethrough (`/StrikeOut`).
    StrikeOut,
    /// Freehand ink (`/Ink`).
    Ink,
    /// Rectangle (`/Square`).
    Square,
    /// Ellipse (`/Circle`).
    Circle,
    /// Line (`/Line`).
    Line,
    /// Polygon (`/Polygon`).
    Polygon,
    /// Polyline (`/PolyLine`).
    Polyline,
    /// Removable whiteout. Stored as a `/Square` with an engine marker key.
    Whiteout,
    /// An annotation subtype this module does not create.
    Other,
}

impl AnnotationType {
    /// PDF `/Subtype` name written for this kind.
    #[must_use]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Stamp => "Stamp",
            Self::Highlight => "Highlight",
            Self::Underline => "Underline",
            Self::StrikeOut => "StrikeOut",
            Self::Ink => "Ink",
            Self::Square | Self::Whiteout => "Square",
            Self::Circle => "Circle",
            Self::Line => "Line",
            Self::Polygon => "Polygon",
            Self::Polyline => "PolyLine",
            Self::Other => "Unknown",
        }
    }

    /// Stable identifier used in inventories and exports.
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Text => "note",
            Self::Stamp => "stamp",
            Self::Highlight => "highlight",
            Self::Underline => "underline",
            Self::StrikeOut => "strikethrough",
            Self::Ink => "pencil",
            Self::Square => "rectangle",
            Self::Circle => "ellipse",
            Self::Line | Self::Polygon | Self::Polyline => "line",
            Self::Whiteout => "whiteout",
            Self::Other => "other",
        }
    }

    /// Classify a PDF subtype name and the engine's whiteout marker.
    #[must_use]
    pub fn from_pdf(subtype: &str, whiteout: bool) -> Self {
        if whiteout {
            return Self::Whiteout;
        }
        match subtype {
            "Text" => Self::Text,
            "Stamp" => Self::Stamp,
            "Highlight" => Self::Highlight,
            "Underline" => Self::Underline,
            "StrikeOut" => Self::StrikeOut,
            "Ink" => Self::Ink,
            "Square" => Self::Square,
            "Circle" => Self::Circle,
            "Line" => Self::Line,
            "Polygon" => Self::Polygon,
            "PolyLine" => Self::Polyline,
            _ => Self::Other,
        }
    }

    /// Whether this kind is a text-markup annotation.
    #[must_use]
    pub const fn is_markup(self) -> bool {
        matches!(self, Self::Highlight | Self::Underline | Self::StrikeOut)
    }

    /// Whether this kind is a vector shape or freehand stroke.
    #[must_use]
    pub const fn is_drawing(self) -> bool {
        matches!(
            self,
            Self::Ink | Self::Square | Self::Circle | Self::Line | Self::Polygon | Self::Polyline
        )
    }
}

/// Line-end decoration for a `/Line` annotation (used for arrows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum LineEnding {
    /// No decoration.
    #[default]
    None,
    /// Open arrow head.
    OpenArrow,
    /// Filled arrow head.
    ClosedArrow,
}

impl LineEnding {
    /// PDF line-ending name written into `/LE`.
    #[must_use]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::OpenArrow => "OpenArrow",
            Self::ClosedArrow => "ClosedArrow",
        }
    }

    /// Parse a PDF line-ending name.
    #[must_use]
    pub fn from_pdf(value: &str) -> Self {
        match value {
            "OpenArrow" => Self::OpenArrow,
            "ClosedArrow" => Self::ClosedArrow,
            _ => Self::None,
        }
    }
}

/// Opaque handle to an annotation object.
///
/// The pair is the underlying PDF object id; it is exposed as plain data so
/// callers never need the parser crate, and it stays stable for a document
/// generation (until a destructive apply rebuilds the file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct AnnotationId {
    pub(crate) object: u32,
    pub(crate) generation: u16,
}

impl AnnotationId {
    /// Build a handle from explicit PDF object numbers (for fixtures and
    /// serialised inventories).
    #[must_use]
    pub const fn from_numbers(object: u32, generation: u16) -> Self {
        Self { object, generation }
    }

    /// Numeric object number of the underlying PDF object.
    #[must_use]
    pub const fn object_number(self) -> u32 {
        self.object
    }

    /// Generation number of the underlying PDF object.
    #[must_use]
    pub const fn generation_number(self) -> u16 {
        self.generation
    }

    fn from_object_id(id: ObjectId) -> Self {
        Self {
            object: id.0,
            generation: id.1,
        }
    }

    fn to_object_id(self) -> ObjectId {
        (self.object, self.generation)
    }
}

/// One annotation as reported by the inventory API.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnnotationRecord {
    /// Stable handle for editing, deleting, or applying this annotation.
    pub id: AnnotationId,
    /// 1-based page number carrying the annotation.
    pub page: u32,
    /// Annotation kind, including the removable-whiteout marker.
    pub kind: AnnotationType,
    /// Raw PDF `/Subtype` name.
    pub subtype: String,
    /// Annotation rectangle in page coordinates.
    pub rect: PageBox,
    /// Author (`/T`) text.
    pub author: Option<String>,
    /// Contents (`/Contents`) text.
    pub contents: Option<String>,
    /// Modification date (`/M`) text.
    pub modified: Option<String>,
    /// Short subject (`/Subj`) text.
    pub subject: Option<String>,
    /// Stamp name (`/Name`) or engine annotation name (`/NM`).
    pub name: Option<String>,
    /// Stroke colour (`/C`), when present.
    pub color: Option<[f64; 3]>,
    /// Interior colour (`/IC`), when present.
    pub fill: Option<[f64; 3]>,
    /// Opacity (`/CA`), defaulting to 1.0.
    pub opacity: f64,
    /// Stroke width from `/BS` or `/Border`, defaulting to 1.0.
    pub width: f64,
    /// Quad points from `/QuadPoints`, as `(x, y)` pairs in page space.
    pub quad_points: Vec<(f64, f64)>,
    /// Ink strokes from `/InkList`, each a list of page-space points.
    pub ink_points: Vec<Vec<(f64, f64)>>,
    /// `/L` endpoints for line and arrow annotations (zero or two points).
    pub line_endpoints: Vec<(f64, f64)>,
    /// Polygon/polyline `/Vertices` in page space.
    pub points: Vec<(f64, f64)>,
    /// Line-ending decorations from `/LE`.
    pub line_ends: Option<(LineEnding, LineEnding)>,
    /// Whether a normal appearance stream is present.
    pub has_appearance: bool,
    /// One-line human-readable summary for review lists.
    pub summary: String,
}

impl AnnotationRecord {
    /// Text used for text-based filtering (author, contents, subject, name).
    #[must_use]
    pub fn searchable_text(&self) -> String {
        let mut parts = Vec::new();
        for text in [&self.author, &self.contents, &self.subject, &self.name]
            .into_iter()
            .flatten()
        {
            parts.push(text.as_str());
        }
        parts.push(self.summary.as_str());
        parts.join(" ")
    }
}

/// Filter for [`Document::annotation_inventory`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnnotationFilter {
    /// Keep only one annotation kind.
    pub kind: Option<AnnotationType>,
    /// Keep only one 1-based page.
    pub page: Option<u32>,
    /// Case-insensitive substring of author text.
    pub author_contains: Option<String>,
    /// Case-insensitive substring of any text field.
    pub text_contains: Option<String>,
}

impl AnnotationFilter {
    /// Filter that keeps every annotation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Restrict the inventory to one kind.
    #[must_use]
    pub const fn with_kind(mut self, kind: AnnotationType) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Restrict the inventory to one page.
    #[must_use]
    pub const fn with_page(mut self, page: u32) -> Self {
        self.page = Some(page);
        self
    }

    /// Restrict the inventory by author substring.
    #[must_use]
    pub fn with_author(mut self, needle: impl Into<String>) -> Self {
        self.author_contains = Some(needle.into());
        self
    }

    /// Restrict the inventory by text substring.
    #[must_use]
    pub fn with_text(mut self, needle: impl Into<String>) -> Self {
        self.text_contains = Some(needle.into());
        self
    }

    fn matches(&self, record: &AnnotationRecord) -> bool {
        if let Some(kind) = self.kind {
            if record.kind != kind {
                return false;
            }
        }
        if let Some(page) = self.page {
            if record.page != page {
                return false;
            }
        }
        if let Some(needle) = &self.author_contains {
            if !contains_case_insensitive(record.author.as_deref(), needle) {
                return false;
            }
        }
        if let Some(needle) = &self.text_contains {
            if !contains_case_insensitive(Some(&record.searchable_text()), needle) {
                return false;
            }
        }
        true
    }
}

fn contains_case_insensitive(haystack: Option<&str>, needle: &str) -> bool {
    let Some(haystack) = haystack else {
        return false;
    };
    if needle.is_empty() {
        return true;
    }
    let haystack = haystack.to_lowercase();
    let needle = needle.to_lowercase();
    haystack.contains(&needle)
}

/// Everything needed to author one annotation.
///
/// Fields that do not apply to the selected kind are ignored. The engine
/// validates geometry, page numbers, colours, opacity, and anchoring before
/// writing anything.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationSpec {
    /// Annotation kind to create.
    pub kind: AnnotationType,
    /// 1-based target page.
    pub page: u32,
    /// Placement rectangle in page coordinates. For markup, this is derived
    /// from the located text span instead.
    pub rect: PageBox,
    /// Author written to `/T`.
    pub author: Option<String>,
    /// Text written to `/Contents`.
    pub contents: Option<String>,
    /// Stroke colour in `0.0..=1.0` components.
    pub color: Option<[f64; 3]>,
    /// Interior colour in `0.0..=1.0` components.
    pub fill: Option<[f64; 3]>,
    /// Opacity in `0.0..=1.0`.
    pub opacity: f64,
    /// Stroke width in points.
    pub width: f64,
    /// Stamp label, stamp text, or markup search phrase.
    pub text: Option<String>,
    /// Optional stamp image bytes (JPEG or PNG).
    pub image_bytes: Option<Vec<u8>>,
    /// Stamp name for built-in text stamps (for example `Approved`).
    pub stamp_name: Option<String>,
    /// Ink strokes in page coordinates.
    pub strokes: Vec<Vec<(f64, f64)>>,
    /// Polygon/polyline points in page coordinates.
    pub points: Vec<(f64, f64)>,
    /// Line-ending decorations for `/Line` annotations.
    pub line_ends: Option<(LineEnding, LineEnding)>,
    /// Explicit `/L` endpoints for line and arrow annotations. When absent,
    /// the endpoints are derived from the placement rectangle.
    pub line_endpoints: Option<((f64, f64), (f64, f64))>,
    /// Zero-based occurrence of a markup phrase to anchor.
    pub occurrence: usize,
    /// Explicit modification date (`D:` PDF date). Generated when absent.
    pub modified: Option<String>,
}

impl AnnotationSpec {
    /// A spec with neutral defaults for `kind`, `page`, and `rect`.
    #[must_use]
    pub fn new(kind: AnnotationType, page: u32, rect: PageBox) -> Self {
        Self {
            kind,
            page,
            rect,
            author: None,
            contents: None,
            color: None,
            fill: None,
            opacity: 1.0,
            width: 1.0,
            text: None,
            image_bytes: None,
            stamp_name: None,
            strokes: Vec::new(),
            points: Vec::new(),
            line_ends: None,
            line_endpoints: None,
            occurrence: 0,
            modified: None,
        }
    }

    /// Set the author.
    #[must_use]
    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// Set the annotation contents.
    #[must_use]
    pub fn with_contents(mut self, contents: impl Into<String>) -> Self {
        self.contents = Some(contents.into());
        self
    }

    /// Set the stroke colour.
    #[must_use]
    pub const fn with_color(mut self, color: [f64; 3]) -> Self {
        self.color = Some(color);
        self
    }

    /// Set the interior colour.
    #[must_use]
    pub const fn with_fill(mut self, fill: [f64; 3]) -> Self {
        self.fill = Some(fill);
        self
    }

    /// Set the opacity.
    #[must_use]
    pub const fn with_opacity(mut self, opacity: f64) -> Self {
        self.opacity = opacity;
        self
    }

    /// Set the stroke width.
    #[must_use]
    pub const fn with_width(mut self, width: f64) -> Self {
        self.width = width;
        self
    }

    /// Set stamp text or the markup search phrase.
    #[must_use]
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// Attach a stamp image (JPEG or PNG bytes).
    #[must_use]
    pub fn with_image(mut self, bytes: Vec<u8>) -> Self {
        self.image_bytes = Some(bytes);
        self
    }

    /// Set a built-in stamp name.
    #[must_use]
    pub fn with_stamp_name(mut self, name: impl Into<String>) -> Self {
        self.stamp_name = Some(name.into());
        self
    }

    /// Set freehand strokes.
    #[must_use]
    pub fn with_strokes(mut self, strokes: Vec<Vec<(f64, f64)>>) -> Self {
        self.strokes = strokes;
        self
    }

    /// Set polygon/polyline points.
    #[must_use]
    pub fn with_points(mut self, points: Vec<(f64, f64)>) -> Self {
        self.points = points;
        self
    }

    /// Set line-ending decorations.
    #[must_use]
    pub const fn with_line_ends(mut self, start: LineEnding, end: LineEnding) -> Self {
        self.line_ends = Some((start, end));
        self
    }

    /// Set explicit `/L` endpoints in page coordinates.
    #[must_use]
    pub const fn with_line_endpoints(mut self, start: (f64, f64), end: (f64, f64)) -> Self {
        self.line_endpoints = Some((start, end));
        self
    }

    /// Choose which occurrence of a markup phrase to anchor.
    #[must_use]
    pub const fn with_occurrence(mut self, occurrence: usize) -> Self {
        self.occurrence = occurrence;
        self
    }

    /// Set an explicit modification date.
    #[must_use]
    pub fn with_modified(mut self, modified: impl Into<String>) -> Self {
        self.modified = Some(modified.into());
        self
    }

    /// Validate the spec before any object is written.
    ///
    /// # Errors
    /// Usage error for an out-of-range page, degenerate geometry, invalid
    /// colour/opacity/width, or a kind-specific missing input (markup phrase,
    /// stamp text or image, ink strokes, polygon points).
    pub fn validate(&self, doc: &crate::Document) -> Result<()> {
        doc.require_in_range(&[self.page], "annotation")?;
        if (self.rect.width() <= 0.0 || self.rect.height() <= 0.0)
            && self.kind != AnnotationType::Ink
            && !self.kind.is_markup()
        {
            return Err(usage(
                "annotation placement needs a positive width and height",
            ));
        }
        for value in [
            self.rect.x1,
            self.rect.y1,
            self.rect.x2,
            self.rect.y2,
            self.opacity,
            self.width,
        ] {
            if !value.is_finite() {
                return Err(usage(
                    "annotation coordinates, opacity, and width must be finite",
                ));
            }
        }
        if !(0.0..=1.0).contains(&self.opacity) {
            return Err(usage("annotation opacity must be between 0 and 1"));
        }
        if self.width <= 0.0 || self.width > 100.0 {
            return Err(usage(
                "annotation stroke width must be between 0 and 100 points",
            ));
        }
        for color in [self.color, self.fill].into_iter().flatten() {
            for component in color {
                if !component.is_finite() || !(0.0..=1.0).contains(&component) {
                    return Err(usage(
                        "annotation colour components must be between 0 and 1",
                    ));
                }
            }
        }
        if self.kind.is_markup() && self.text.as_deref().unwrap_or("").is_empty() {
            return Err(usage(
                "text markup needs a phrase to anchor to real page text",
            ));
        }
        if self.kind == AnnotationType::Stamp
            && self.image_bytes.is_none()
            && self.text.as_deref().unwrap_or("").is_empty()
        {
            return Err(usage("a stamp needs text or an image"));
        }
        if self.kind == AnnotationType::Ink {
            let has_point = self.strokes.iter().any(|stroke| stroke.len() >= 2);
            if !has_point {
                return Err(usage(
                    "freehand ink needs at least one stroke of two points",
                ));
            }
            for stroke in &self.strokes {
                for (x, y) in stroke {
                    if !x.is_finite() || !y.is_finite() {
                        return Err(usage("ink points must be finite numbers"));
                    }
                }
            }
        }
        if matches!(
            self.kind,
            AnnotationType::Polygon | AnnotationType::Polyline
        ) && self.points.len() < 2
        {
            return Err(usage(
                "polygon and polyline annotations need at least two points",
            ));
        }
        if let Some((start, end)) = self.line_endpoints {
            if !start.0.is_finite()
                || !start.1.is_finite()
                || !end.0.is_finite()
                || !end.1.is_finite()
            {
                return Err(usage("line endpoints must be finite numbers"));
            }
        }
        if self.kind == AnnotationType::Whiteout && self.rect.width() <= 0.0 {
            return Err(usage("whiteout needs a positive width and height"));
        }
        Ok(())
    }
}

/// Field-level edit applied to an existing annotation.
///
/// `None` means "leave unchanged". Supplying empty text clears the field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnnotationPatch {
    /// Replace the rectangle (move and/or resize).
    pub rect: Option<PageBox>,
    /// Replace the author (`/T`).
    pub author: Option<String>,
    /// Replace the contents (`/Contents`).
    pub contents: Option<String>,
    /// Replace the subject (`/Subj`).
    pub subject: Option<String>,
    /// Replace the stroke colour (`/C`).
    pub color: Option<[f64; 3]>,
    /// Replace the interior colour (`/IC`).
    pub fill: Option<[f64; 3]>,
    /// Replace the opacity (`/CA`).
    pub opacity: Option<f64>,
    /// Replace the stroke width (`/BS /W`).
    pub width: Option<f64>,
    /// Replace `/L` endpoints for line and arrow annotations.
    pub line_endpoints: Option<((f64, f64), (f64, f64))>,
}

impl AnnotationPatch {
    /// An empty patch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Change the rectangle.
    #[must_use]
    pub const fn with_rect(mut self, rect: PageBox) -> Self {
        self.rect = Some(rect);
        self
    }

    /// Change the author.
    #[must_use]
    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// Change the contents.
    #[must_use]
    pub fn with_contents(mut self, contents: impl Into<String>) -> Self {
        self.contents = Some(contents.into());
        self
    }

    /// Change the colour.
    #[must_use]
    pub const fn with_color(mut self, color: [f64; 3]) -> Self {
        self.color = Some(color);
        self
    }

    /// Change the opacity.
    #[must_use]
    pub const fn with_opacity(mut self, opacity: f64) -> Self {
        self.opacity = Some(opacity);
        self
    }

    /// Change the stroke width.
    #[must_use]
    pub const fn with_width(mut self, width: f64) -> Self {
        self.width = Some(width);
        self
    }

    fn is_empty(&self) -> bool {
        self.rect.is_none()
            && self.author.is_none()
            && self.contents.is_none()
            && self.subject.is_none()
            && self.color.is_none()
            && self.fill.is_none()
            && self.opacity.is_none()
            && self.width.is_none()
            && self.line_endpoints.is_none()
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "PDF real objects are f32 by definition in the pinned parser"
)]
fn real_object(value: f64) -> Object {
    Object::Real(value as f32)
}

fn color_object(color: [f64; 3]) -> Object {
    Object::Array(color.map(real_object).to_vec())
}

fn pdf_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_timestamp(seconds)
}

fn format_timestamp(seconds: u64) -> String {
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let within_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = within_day / 3600;
    let minute = (within_day % 3600) / 60;
    let second = within_day % 60;
    format!("D:{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}Z")
}

/// Days since the Unix epoch to a civil date (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn help_message(kind: AnnotationType) -> String {
    format!(
        "{} annotation needs a valid page, placement, and properties",
        kind.identifier()
    )
}

fn find_page_id(doc: &crate::Document, page: u32) -> Result<ObjectId> {
    doc.inner
        .get_pages()
        .get(&page)
        .copied()
        .ok_or_else(|| usage(format!("annotation page {page} is out of range")))
}

fn ensure_helvetica(doc: &mut crate::Document) -> Result<ObjectId> {
    let existing = doc
        .inner
        .objects
        .iter()
        .find(|(_, object)| {
            crate::document::dict_of_object(object).is_some_and(|dict| {
                dict_name(&doc.inner, dict, b"Type").as_deref() == Some("Font")
                    && dict_name(&doc.inner, dict, b"BaseFont").as_deref() == Some("Helvetica")
            })
        })
        .map(|(id, _)| *id);
    if let Some(id) = existing {
        return Ok(id);
    }
    let mut font = Dictionary::new();
    font.set(b"Type", name("Font"));
    font.set(b"Subtype", name("Type1"));
    font.set(b"BaseFont", name("Helvetica"));
    font.set(b"Encoding", name("WinAnsiEncoding"));
    add_object_checked(&mut doc.inner, Object::Dictionary(font))
}

fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn text_line(text: &str, size: f64, x: f64, y: f64) -> String {
    format!(
        "BT /Helv {} Tf 1 0 0 1 {x} {y} Tm ({}) Tj ET\n",
        number_text(size),
        escape_text(text)
    )
}

fn anchor_spans(doc: &crate::Document, spec: &AnnotationSpec) -> Result<Vec<PageBox>> {
    let Some(phrase) = spec.text.as_deref() else {
        return Err(usage("text markup needs a phrase to anchor"));
    };
    let spans = doc.find_text_spans(spec.page, phrase)?;
    if spans.is_empty() {
        return Err(usage(format!(
            "the phrase '{phrase}' was not found as selectable text on page {}; markup needs real text to anchor to",
            spec.page
        )));
    }
    let Some(box_rect) = spans.get(spec.occurrence) else {
        return Err(usage(format!(
            "markup occurrence {} is out of range; the phrase occurs {} time(s) on page {}",
            spec.occurrence + 1,
            spans.len(),
            spec.page
        )));
    };
    Ok(vec![*box_rect])
}

fn quad_numbers(rect: PageBox) -> Vec<Object> {
    vec![
        real_object(rect.x1),
        real_object(rect.y2),
        real_object(rect.x2),
        real_object(rect.y2),
        real_object(rect.x1),
        real_object(rect.y1),
        real_object(rect.x2),
        real_object(rect.y1),
    ]
}

fn point_array(points: &[(f64, f64)]) -> Object {
    Object::Array(
        points
            .iter()
            .flat_map(|(x, y)| [real_object(*x), real_object(*y)])
            .collect(),
    )
}

fn embed_image(doc: &mut crate::Document, bytes: &[u8]) -> Result<(ObjectId, u32, u32, bool)> {
    if bytes.is_empty() {
        return Err(usage("stamp image bytes are empty"));
    }
    let decoded = image::load_from_memory(bytes)
        .map_err(|_| usage("stamp image must be a valid PNG or JPEG file"))?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err(usage(
            "stamp image dimensions must be between 1 and 4096 pixels",
        ));
    }
    let is_jpeg = bytes.starts_with(&[0xFF, 0xD8]);
    let (width, height, payload) = if is_jpeg {
        (width, height, bytes.to_vec())
    } else {
        // Use the dimensions of the very same buffer that supplies the
        // payload, so a tall or wide PNG can never disagree with its stream.
        let rgb = if width.max(height) > 2048 {
            decoded.thumbnail(2048, 2048).to_rgb8()
        } else {
            decoded.to_rgb8()
        };
        let scaled_width = rgb.width();
        let scaled_height = rgb.height();
        (scaled_width, scaled_height, rgb.as_raw().clone())
    };
    let mut dict = Dictionary::new();
    dict.set(b"Type", name("XObject"));
    dict.set(b"Subtype", name("Image"));
    dict.set(b"Width", Object::Integer(i64::from(width)));
    dict.set(b"Height", Object::Integer(i64::from(height)));
    dict.set(b"ColorSpace", name("DeviceRGB"));
    dict.set(b"BitsPerComponent", Object::Integer(8));
    dict.set(
        b"Length",
        Object::Integer(i64::try_from(payload.len()).unwrap_or(i64::MAX)),
    );
    if is_jpeg {
        dict.set(b"Filter", name("DCTDecode"));
    }
    let id = add_object_checked(&mut doc.inner, Object::Stream(Stream::new(dict, payload)))?;
    Ok((id, width, height, is_jpeg))
}

// i18n-exempt: clippy allow reasons, not UI copy.
#[allow(
    clippy::format_push_string,
    clippy::too_many_lines,
    reason = "a PDF content stream is assembled from small, explicit drawing operators"
)]
fn appearance_content(
    _doc: &crate::Document,
    spec: &AnnotationSpec,
    rect: PageBox,
    spans: &[PageBox],
    image: Option<(ObjectId, u32, u32, bool)>,
) -> String {
    let width = rect.width();
    let height = rect.height();
    let stroke = spec.color.unwrap_or([0.0, 0.0, 0.0]);
    let color_text = format!(
        "{} {} {} RG {} {} {} rg",
        number_text(stroke[0]),
        number_text(stroke[1]),
        number_text(stroke[2]),
        number_text(stroke[0]),
        number_text(stroke[1]),
        number_text(stroke[2])
    );
    let opacity = spec.opacity;
    let mut content = format!("/Gs0 gs\nq\n{color_text}\n{} w\n", number_text(spec.width));
    match spec.kind {
        AnnotationType::Text => {
            content.push_str("0.95 0.82 0.25 rg\n0 0 ");
            content.push_str(&format!(
                "{} {} re f\n",
                number_text(width),
                number_text(height)
            ));
            content.push_str("0 0 0 RG\n");
            content.push_str(&text_line("Note", 8.0, 3.0, height - 12.0));
        }
        AnnotationType::Stamp => {
            content.push_str("0 0 ");
            content.push_str(&format!(
                "{} {} re S\n",
                number_text(width),
                number_text(height)
            ));
            if let Some((_, image_width, image_height, _)) = image {
                let scale_x = width / f64::from(image_width);
                let scale_y = height / f64::from(image_height);
                content.push_str(&format!(
                    "q {} 0 0 {} 0 0 cm /Im0 Do Q\n",
                    number_text(scale_x * f64::from(image_width)),
                    number_text(scale_y * f64::from(image_height))
                ));
            } else {
                let label = spec
                    .stamp_name
                    .as_deref()
                    .or(spec.text.as_deref())
                    .unwrap_or("Stamp");
                let font_size = (height * 0.32).clamp(6.0, 28.0);
                content.push_str(&text_line(label, font_size, 4.0, height * 0.42));
            }
        }
        AnnotationType::Highlight | AnnotationType::Underline | AnnotationType::StrikeOut => {
            for span in spans {
                let x = span.x1 - rect.x1;
                let y = span.y1 - rect.y1;
                let span_width = span.width();
                let span_height = span.height();
                match spec.kind {
                    AnnotationType::Highlight => content.push_str(&format!(
                        "{} {} {} rg {} {} {} {} re f\n",
                        number_text(stroke[0]),
                        number_text(stroke[1]),
                        number_text(stroke[2]),
                        number_text(x),
                        number_text(y),
                        number_text(span_width),
                        number_text(span_height)
                    )),
                    AnnotationType::Underline => content.push_str(&format!(
                        "{} {} m {} {} l S\n",
                        number_text(x),
                        number_text(y + 1.0),
                        number_text(x + span_width),
                        number_text(y + 1.0)
                    )),
                    AnnotationType::StrikeOut => content.push_str(&format!(
                        "{} {} m {} {} l S\n",
                        number_text(x),
                        number_text(y + span_height * 0.5),
                        number_text(x + span_width),
                        number_text(y + span_height * 0.5)
                    )),
                    _ => {}
                }
            }
        }
        AnnotationType::Ink => {
            for stroke_points in &spec.strokes {
                if let Some((first_x, first_y)) = stroke_points.first() {
                    content.push_str(&format!(
                        "{} {} m\n",
                        number_text(first_x - rect.x1),
                        number_text(first_y - rect.y1)
                    ));
                    for (x, y) in stroke_points.iter().skip(1) {
                        content.push_str(&format!(
                            "{} {} l\n",
                            number_text(x - rect.x1),
                            number_text(y - rect.y1)
                        ));
                    }
                    content.push_str("S\n");
                }
            }
        }
        AnnotationType::Square | AnnotationType::Whiteout => {
            let fill = spec.fill.unwrap_or([1.0, 1.0, 1.0]);
            content.push_str(&format!(
                "{} {} {} rg 0 0 {} {} re f\n",
                number_text(fill[0]),
                number_text(fill[1]),
                number_text(fill[2]),
                number_text(width),
                number_text(height)
            ));
            content.push_str(&format!(
                "0 0 {} {} re S\n",
                number_text(width),
                number_text(height)
            ));
        }
        AnnotationType::Circle => {
            let fill = spec.fill.unwrap_or([0.0, 0.0, 0.0]);
            let rx = width / 2.0;
            let ry = height / 2.0;
            let k = 0.552_284_8;
            let curve = |x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64| {
                format!(
                    "{} {} {} {} {} {} c\n",
                    number_text(x1),
                    number_text(y1),
                    number_text(x2),
                    number_text(y2),
                    number_text(x3),
                    number_text(y3)
                )
            };
            content.push_str(&format!(
                "{} {} {} rg {} {} m\n",
                number_text(fill[0]),
                number_text(fill[1]),
                number_text(fill[2]),
                number_text(rx),
                number_text(ry)
            ));
            content.push_str(&curve(rx, ry + ry * k, rx - rx * k, ry + ry * k, 0.0, ry));
            content.push_str(&curve(-rx * k, ry, -rx, ry + ry * k, -rx, ry));
            content.push_str(&curve(-rx, ry - ry * k, -rx * k, ry - ry * k, 0.0, 0.0));
            content.push_str(&curve(rx * k, 0.0, rx, ry - ry * k, rx, ry));
            content.push_str("f\nS\n");
        }
        AnnotationType::Line => {
            let ((start_x, start_y), (end_x, end_y)) = spec
                .line_endpoints
                .unwrap_or(((rect.x1, rect.y2), (rect.x2, rect.y1)));
            let local_start_x = start_x - rect.x1;
            let local_start_y = start_y - rect.y1;
            let local_end_x = end_x - rect.x1;
            let local_end_y = end_y - rect.y1;
            content.push_str(&format!(
                "{} {} m {} {} l S\n",
                number_text(local_start_x),
                number_text(local_start_y),
                number_text(local_end_x),
                number_text(local_end_y)
            ));
            let direction_x = local_end_x - local_start_x;
            let direction_y = local_end_y - local_start_y;
            let length = (direction_x * direction_x + direction_y * direction_y)
                .sqrt()
                .max(1.0);
            let unit_x = direction_x / length;
            let unit_y = direction_y / length;
            let endings = spec
                .line_ends
                .map_or((LineEnding::None, LineEnding::None), |(a, b)| (a, b));
            for (at_start, ending) in [(true, endings.0), (false, endings.1)] {
                if ending == LineEnding::None {
                    continue;
                }
                let (point_x, point_y, forward_x, forward_y) = if at_start {
                    (local_start_x, local_start_y, -unit_x, -unit_y)
                } else {
                    (local_end_x, local_end_y, unit_x, unit_y)
                };
                let size = 6.0 + spec.width;
                let wing = size * 0.45;
                content.push_str(&format!(
                    "{} {} m {} {} l {} {} l h {}\n",
                    number_text(point_x),
                    number_text(point_y),
                    number_text(point_x + forward_x * size - forward_y * wing),
                    number_text(point_y + forward_y * size + forward_x * wing),
                    number_text(point_x + forward_x * size + forward_y * wing),
                    number_text(point_y + forward_y * size - forward_x * wing),
                    if ending == LineEnding::ClosedArrow {
                        "f"
                    } else {
                        "S"
                    }
                ));
            }
        }
        AnnotationType::Polygon | AnnotationType::Polyline => {
            if let Some((first_x, first_y)) = spec.points.first() {
                content.push_str(&format!(
                    "{} {} m\n",
                    number_text(first_x - rect.x1),
                    number_text(first_y - rect.y1)
                ));
                for (x, y) in spec.points.iter().skip(1) {
                    content.push_str(&format!(
                        "{} {} l\n",
                        number_text(x - rect.x1),
                        number_text(y - rect.y1)
                    ));
                }
                if spec.kind == AnnotationType::Polygon {
                    content.push_str("h\n");
                }
                content.push_str("S\n");
            }
        }
        AnnotationType::Other => {}
    }
    content.push_str("Q\n");
    let _ = opacity;
    content
}

fn attach_appearance(
    doc: &mut crate::Document,
    annotation: ObjectId,
    spec: &AnnotationSpec,
    rect: PageBox,
    spans: &[PageBox],
) -> Result<()> {
    let image = match (&spec.kind, &spec.image_bytes) {
        (AnnotationType::Stamp, Some(bytes)) => Some(embed_image(doc, bytes)?),
        _ => None,
    };
    let content = appearance_content(doc, spec, rect, spans, image);
    let font =
        if matches!(spec.kind, AnnotationType::Text | AnnotationType::Stamp) && image.is_none() {
            Some(ensure_helvetica(doc)?)
        } else {
            None
        };
    // Every appearance stream starts with `/Gs0 gs`, so Gs0 must exist for
    // every kind, not only for markup. Markup additionally uses Multiply
    // blending so overlapping highlights behave as expected.
    let mut graphics_state = Dictionary::new();
    graphics_state.set(b"CA", real_object(spec.opacity));
    graphics_state.set(b"ca", real_object(spec.opacity));
    if spec.kind.is_markup() {
        graphics_state.set(b"BM", name("Multiply"));
    }
    let graphics_state_id = add_object_checked(&mut doc.inner, Object::Dictionary(graphics_state))?;
    let ap_id = ap_with_resources(doc, font, image, graphics_state_id, content, rect)?;
    let mut appearance = Dictionary::new();
    appearance.set(b"N", Object::Reference(ap_id));
    let dict = doc
        .inner
        .get_dictionary_mut(annotation)
        .map_err(|_| usage("annotation dictionary could not be updated"))?;
    dict.set(b"AP", Object::Dictionary(appearance));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn ap_with_resources(
    doc: &mut crate::Document,
    font: Option<ObjectId>,
    image: Option<(ObjectId, u32, u32, bool)>,
    graphics_state: ObjectId,
    content: String,
    rect: PageBox,
) -> Result<ObjectId> {
    let ap_id = appearance_stream(
        &mut doc.inner,
        rect.width(),
        rect.height(),
        font,
        content.into_bytes(),
    )?;
    let mut resources = doc
        .inner
        .objects
        .get(&ap_id)
        .and_then(crate::document::dict_of_object)
        .and_then(|dict| dict.get(b"Resources").ok())
        .and_then(|value| crate::document::resolved_dict_owned(&doc.inner, value))
        .unwrap_or_default();
    let mut states = Dictionary::new();
    states.set(b"Gs0", Object::Reference(graphics_state));
    resources.set(b"ExtGState", Object::Dictionary(states));
    if let Some((image_id, _, _, _)) = image {
        let mut xobjects = Dictionary::new();
        xobjects.set(b"Im0", Object::Reference(image_id));
        resources.set(b"XObject", Object::Dictionary(xobjects));
    }
    if let Object::Stream(stream) = doc
        .inner
        .objects
        .get_mut(&ap_id)
        .ok_or_else(|| usage("appearance stream could not be updated"))?
    {
        stream.dict.set(b"Resources", Object::Dictionary(resources));
    }
    Ok(ap_id)
}

fn append_to_page(doc: &mut crate::Document, page_id: ObjectId, id: ObjectId) -> Result<()> {
    let page = doc
        .inner
        .get_dictionary(page_id)
        .map_err(|_| usage("page dictionary could not be read"))?;
    let mut entries = page
        .get(b"Annots")
        .ok()
        .and_then(|value| resolved_array_owned(&doc.inner, value))
        .unwrap_or_default();
    entries.push(Object::Reference(id));
    let page = doc
        .inner
        .get_dictionary_mut(page_id)
        .map_err(|_| usage("page dictionary could not be updated"))?;
    page.set(b"Annots", Object::Array(entries));
    Ok(())
}

fn remove_from_page(doc: &mut crate::Document, page_id: ObjectId, id: ObjectId) -> Result<()> {
    let page = doc
        .inner
        .get_dictionary(page_id)
        .map_err(|_| usage("page dictionary could not be read"))?;
    let entries = page
        .get(b"Annots")
        .ok()
        .and_then(|value| resolved_array_owned(&doc.inner, value))
        .unwrap_or_default();
    let kept: Vec<Object> = entries
        .into_iter()
        .filter(|entry| entry.as_reference().ok() != Some(id))
        .collect();
    if kept.is_empty() {
        if let Ok(page) = doc.inner.get_dictionary_mut(page_id) {
            page.remove(b"Annots");
        }
    } else {
        let page = doc
            .inner
            .get_dictionary_mut(page_id)
            .map_err(|_| usage("page dictionary could not be updated"))?;
        page.set(b"Annots", Object::Array(kept));
    }
    Ok(())
}

fn annotation_object(doc: &lopdf::Document, id: AnnotationId) -> Option<Dictionary> {
    doc.objects
        .get(&id.to_object_id())
        .and_then(crate::document::dict_of_object)
        .cloned()
}

fn page_of_annotation(doc: &lopdf::Document, id: AnnotationId) -> Option<(u32, ObjectId)> {
    doc.get_pages()
        .iter()
        .find(|(_, page_id)| {
            doc.objects
                .get(page_id)
                .and_then(|object| object.as_dict().ok())
                .and_then(|page| page.get(b"Annots").ok())
                .and_then(|value| resolved_array_owned(doc, value))
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry.as_reference().ok() == Some(id.to_object_id()))
                })
        })
        .map(|(number, page_id)| (*number, *page_id))
}

fn color_from_object(doc: &lopdf::Document, dict: &Dictionary, key: &[u8]) -> Option<[f64; 3]> {
    let value = dict.get(key).ok()?;
    let items = resolved_array_owned(doc, value)?;
    if items.len() != 3 {
        return None;
    }
    let mut color = [0.0_f64; 3];
    for (slot, item) in color.iter_mut().zip(items.iter()) {
        *slot = float_value(doc, item)?;
    }
    Some(color)
}

fn pairs_from_object(doc: &lopdf::Document, value: &Object) -> Vec<(f64, f64)> {
    let Some(items) = resolved_array_owned(doc, value) else {
        return Vec::new();
    };
    items
        .chunks_exact(2)
        .filter_map(|pair| {
            let x = float_value(doc, &pair[0])?;
            let y = float_value(doc, &pair[1])?;
            Some((x, y))
        })
        .collect()
}

fn spans_from_quads(quad_points: &[(f64, f64)]) -> Vec<PageBox> {
    quad_points
        .chunks_exact(4)
        .filter_map(|quad| {
            let xs = [quad[0].0, quad[1].0, quad[2].0, quad[3].0];
            let ys = [quad[0].1, quad[1].1, quad[2].1, quad[3].1];
            let (x1, x2) = (
                xs.iter().copied().fold(f64::INFINITY, f64::min),
                xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            );
            let (y1, y2) = (
                ys.iter().copied().fold(f64::INFINITY, f64::min),
                ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            );
            if x1.is_finite() && y1.is_finite() {
                Some(PageBox { x1, y1, x2, y2 })
            } else {
                None
            }
        })
        .collect()
}

fn spec_from_record(record: &AnnotationRecord) -> AnnotationSpec {
    let mut spec = AnnotationSpec::new(record.kind, record.page, record.rect)
        .with_opacity(record.opacity)
        .with_width(record.width);
    if let Some(author) = &record.author {
        spec = spec.with_author(author.clone());
    }
    if let Some(contents) = &record.contents {
        spec = spec.with_contents(contents.clone());
    }
    if let Some(color) = record.color {
        spec = spec.with_color(color);
    }
    if let Some(fill) = record.fill {
        spec = spec.with_fill(fill);
    }
    if record.kind == AnnotationType::Stamp {
        if let Some(name) = &record.name {
            spec = spec.with_stamp_name(name.clone());
        }
        if let Some(contents) = &record.contents {
            spec = spec.with_text(contents.clone());
        }
    }
    if record.kind.is_markup() {
        if let Some(contents) = &record.contents {
            spec = spec.with_text(contents.clone());
        }
    }
    if record.kind == AnnotationType::Ink {
        spec = spec.with_strokes(record.ink_points.clone());
    }
    if matches!(
        record.kind,
        AnnotationType::Polygon | AnnotationType::Polyline
    ) {
        spec = spec.with_points(record.points.clone());
    }
    if record.kind == AnnotationType::Line {
        if record.line_endpoints.len() == 2 {
            spec = spec.with_line_endpoints(record.line_endpoints[0], record.line_endpoints[1]);
        }
        if let Some((start, end)) = record.line_ends {
            spec = spec.with_line_ends(start, end);
        }
    }
    spec
}

fn summary_of(record: &AnnotationRecord) -> String {
    let label = record.kind.identifier();
    if let Some(contents) = record.contents.as_deref() {
        if !contents.trim().is_empty() {
            return format!("{label}: {contents}");
        }
    }
    if let Some(name) = record.name.as_deref() {
        return format!("{label}: {name}");
    }
    format!("{label} on page {}", record.page)
}

impl crate::Document {
    /// Create a real standard PDF annotation from `spec`.
    ///
    /// The annotation is appended to the target page's `/Annots` array and
    /// receives a normal appearance stream. Text markup anchors to real page
    /// text through [`Document::find_text_spans`]; a missing phrase is an
    /// error, never a silently misplaced highlight.
    ///
    /// # Errors
    /// Usage error for invalid geometry or a missing kind-specific input;
    /// unsupported-input category when the appearance cannot be written.
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "annotation creation writes one coherent set of standard PDF keys"
    )]
    pub fn add_annotation(&mut self, spec: &AnnotationSpec) -> Result<AnnotationId> {
        spec.validate(self)?;
        let page_id = find_page_id(self, spec.page)?;
        let spans = if spec.kind.is_markup() {
            anchor_spans(self, spec)?
        } else {
            Vec::new()
        };
        let rect = if spec.kind.is_markup() {
            let mut rect = spans[0];
            for span in spans.iter().skip(1) {
                rect.x1 = rect.x1.min(span.x1);
                rect.y1 = rect.y1.min(span.y1);
                rect.x2 = rect.x2.max(span.x2);
                rect.y2 = rect.y2.max(span.y2);
            }
            let pad = 1.0;
            PageBox {
                x1: rect.x1 - pad,
                y1: rect.y1 - pad,
                x2: rect.x2 + pad,
                y2: rect.y2 + pad,
            }
        } else if spec.kind == AnnotationType::Ink {
            let mut xs: Vec<f64> = Vec::new();
            let mut ys: Vec<f64> = Vec::new();
            for (x, y) in spec.strokes.iter().flatten() {
                xs.push(*x);
                ys.push(*y);
            }
            let pad = spec.width.max(2.0);
            let bounds = PageBox {
                x1: xs.iter().copied().fold(f64::INFINITY, f64::min) - pad,
                y1: ys.iter().copied().fold(f64::INFINITY, f64::min) - pad,
                x2: xs.iter().copied().fold(f64::NEG_INFINITY, f64::max) + pad,
                y2: ys.iter().copied().fold(f64::NEG_INFINITY, f64::max) + pad,
            };
            // A perfectly horizontal or vertical drag has a zero span on one
            // axis; pad first, then inflate to the documented minimum so the
            // stored `/Rect` always has positive dimensions (the stroke
            // points are kept exactly as drawn).
            inflate_to_minimum(bounds, MIN_ANNOTATION_EXTENT)
                .ok_or_else(|| usage(help_message(spec.kind)))?
        } else {
            spec.rect
        };
        // Shared with `retarget_annotation` and `update_annotation`: the
        // stored `/Rect` must stay positive after the PDF real (`f32`)
        // conversion, not just in `f64`.
        checked_target_rect(rect)?;
        let id = add_object_checked(&mut self.inner, Object::Dictionary(Dictionary::new()))?;
        let mut dict = Dictionary::new();
        dict.set(b"Type", name("Annot"));
        dict.set(b"Subtype", name(spec.kind.pdf_name()));
        dict.set(b"Rect", crate::form_appearance::rect_object(rect));
        dict.set(b"P", Object::Reference(page_id));
        dict.set(b"F", Object::Integer(4));
        dict.set(b"CA", real_object(spec.opacity));
        dict.set(
            b"M",
            Object::string_literal(spec.modified.clone().unwrap_or_else(pdf_timestamp)),
        );
        dict.set(b"NM", name(&format!("mpdfu-{}-{}", id.0, id.1)));
        if let Some(author) = &spec.author {
            dict.set(b"T", text_object(author));
        }
        if let Some(contents) = &spec.contents {
            dict.set(b"Contents", text_object(contents));
        }
        if let Some(color) = spec.color {
            dict.set(b"C", color_object(color));
        }
        if let Some(fill) = spec.fill {
            dict.set(b"IC", color_object(fill));
        }
        dict.set(
            b"BS",
            Object::Dictionary({
                let mut bs = Dictionary::new();
                bs.set(b"W", real_object(spec.width));
                bs.set(b"S", name("S"));
                bs
            }),
        );
        dict.set(
            b"Border",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                real_object(spec.width),
            ]),
        );
        if spec.kind.is_markup() {
            let quads = Object::Array(spans.iter().flat_map(|span| quad_numbers(*span)).collect());
            dict.set(b"QuadPoints", quads);
        }
        if spec.kind == AnnotationType::Ink {
            let list = Object::Array(
                spec.strokes
                    .iter()
                    .map(|stroke| point_array(stroke))
                    .collect(),
            );
            dict.set(b"InkList", list);
        }
        if matches!(
            spec.kind,
            AnnotationType::Polygon | AnnotationType::Polyline
        ) {
            dict.set(b"Vertices", point_array(&spec.points));
        }
        if spec.kind == AnnotationType::Stamp {
            if let Some(stamp) = &spec.stamp_name {
                dict.set(b"Name", name(stamp));
            }
            if let Some(text) = &spec.text {
                dict.set(b"Contents", text_object(text));
            }
        }
        if spec.kind == AnnotationType::Whiteout {
            dict.set(b"MpdfuWhiteout", Object::Boolean(true));
            dict.set(
                b"C",
                Object::Array(vec![real_object(1.0), real_object(1.0), real_object(1.0)]),
            );
            dict.set(
                b"IC",
                Object::Array(vec![real_object(1.0), real_object(1.0), real_object(1.0)]),
            );
        }
        if spec.kind == AnnotationType::Line {
            let ((start_x, start_y), (end_x, end_y)) = spec
                .line_endpoints
                .unwrap_or(((rect.x1, rect.y2), (rect.x2, rect.y1)));
            dict.set(b"L", point_array(&[(start_x, start_y), (end_x, end_y)]));
        }
        if let Some((start, end)) = spec.line_ends {
            dict.set(
                b"LE",
                Object::Array(vec![name(start.pdf_name()), name(end.pdf_name())]),
            );
        }
        {
            let target = self
                .inner
                .objects
                .get_mut(&id)
                .and_then(|object| object.as_dict_mut().ok())
                .ok_or_else(|| usage("new annotation object could not be written"))?;
            *target = dict;
        }
        attach_appearance(self, id, spec, rect, &spans)?;
        append_to_page(self, page_id, id)?;
        self.touch();
        Ok(AnnotationId::from_object_id(id))
    }

    /// Find every selectable-text span matching `phrase` on a page.
    ///
    /// Best effort for simple content streams; see the module documentation
    /// for the exact limitations. Results are in page coordinates.
    ///
    /// # Errors
    /// Usage error for an out-of-range page or empty phrase.
    pub fn find_text_spans(&self, page: u32, phrase: &str) -> Result<Vec<PageBox>> {
        if phrase.is_empty() {
            return Err(usage("the text to find must not be empty"));
        }
        self.require_in_range(&[page], "text search")?;
        let page_id = self
            .inner
            .get_pages()
            .get(&page)
            .copied()
            .ok_or_else(|| usage(format!("page {page} is out of range")))?;
        let content = self
            .inner
            .get_page_content(page_id)
            .map_err(|_| usage("the page content cannot be read"))?;
        Ok(crate::content_ops::search_text_all(&content, phrase))
    }

    /// Read one annotation by handle.
    ///
    /// # Errors
    /// Unsupported-input category when the annotation object is not a
    /// dictionary.
    pub fn annotation(&self, id: AnnotationId) -> Result<Option<AnnotationRecord>> {
        let Some(dict) = annotation_object(&self.inner, id) else {
            return Ok(None);
        };
        let Some((page, _)) = page_of_annotation(&self.inner, id) else {
            return Ok(None);
        };
        Ok(Some(self.record_from(id, page, &dict)))
    }

    /// List annotations in page order, optionally filtered.
    ///
    /// # Errors
    /// Does not fail for malformed annotations; unreadable fields degrade to
    /// empty values so a review panel stays usable on damaged files.
    pub fn annotation_inventory(&self, filter: &AnnotationFilter) -> Result<Vec<AnnotationRecord>> {
        let pages = self.inner.get_pages();
        let mut out = Vec::new();
        for (page, page_id) in &pages {
            for entry in crate::document::annot_ref_ids(&self.inner, *page_id) {
                let Some(dict) = self
                    .inner
                    .objects
                    .get(&entry)
                    .and_then(crate::document::dict_of_object)
                else {
                    continue;
                };
                let record = self.record_from(AnnotationId::from_object_id(entry), *page, dict);
                if filter.matches(&record) {
                    out.push(record);
                }
            }
        }
        Ok(out)
    }

    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "inventory reads every standard annotation property in one pass"
    )]
    fn record_from(&self, id: AnnotationId, page: u32, dict: &Dictionary) -> AnnotationRecord {
        let subtype =
            dict_name(&self.inner, dict, b"Subtype").unwrap_or_else(|| "Unknown".to_owned());
        let whiteout = dict.get(b"MpdfuWhiteout").ok() == Some(&Object::Boolean(true));
        let kind = AnnotationType::from_pdf(&subtype, whiteout);
        let rect = dict
            .get(b"Rect")
            .ok()
            .and_then(|value| box_from_array(&self.inner, value))
            .unwrap_or(PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 0.0,
                y2: 0.0,
            });
        let author = dict.get(b"T").ok().and_then(|v| text_value(&self.inner, v));
        let contents = dict
            .get(b"Contents")
            .ok()
            .and_then(|v| text_value(&self.inner, v));
        let modified = dict.get(b"M").ok().and_then(|v| text_value(&self.inner, v));
        let subject = dict
            .get(b"Subj")
            .ok()
            .and_then(|v| text_value(&self.inner, v));
        let name = dict
            .get(b"Name")
            .ok()
            .and_then(|value| match resolve(&self.inner, value) {
                Some(Object::Name(bytes)) => Some(crate::document::decode_pdf_name(bytes)),
                _ => None,
            })
            .or_else(|| {
                dict.get(b"NM")
                    .ok()
                    .and_then(|value| text_value(&self.inner, value))
            });
        let color = color_from_object(&self.inner, dict, b"C");
        let fill = color_from_object(&self.inner, dict, b"IC");
        let opacity = dict
            .get(b"CA")
            .ok()
            .and_then(|v| float_value(&self.inner, v))
            .unwrap_or(1.0);
        let width = dict
            .get(b"BS")
            .ok()
            .and_then(|v| crate::document::resolved_dict_owned(&self.inner, v))
            .and_then(|bs| bs.get(b"W").ok().and_then(|w| float_value(&self.inner, w)))
            .or_else(|| {
                dict.get(b"Border")
                    .ok()
                    .and_then(|v| resolved_array_owned(&self.inner, v))
                    .and_then(|items| items.get(2).and_then(|w| float_value(&self.inner, w)))
            })
            .unwrap_or(1.0);
        let quad_points = dict
            .get(b"QuadPoints")
            .ok()
            .map(|value| pairs_from_object(&self.inner, value))
            .unwrap_or_default();
        let ink_points = dict
            .get(b"InkList")
            .ok()
            .and_then(|value| resolved_array_owned(&self.inner, value))
            .map(|strokes| {
                strokes
                    .iter()
                    .filter_map(|stroke| stroke.as_array().ok())
                    .map(|items| {
                        items
                            .chunks_exact(2)
                            .filter_map(|pair| {
                                let x = float_value(&self.inner, &pair[0])?;
                                let y = float_value(&self.inner, &pair[1])?;
                                Some((x, y))
                            })
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let line_endpoints = dict
            .get(b"L")
            .ok()
            .map(|value| pairs_from_object(&self.inner, value))
            .unwrap_or_default();
        let points = dict
            .get(b"Vertices")
            .ok()
            .map(|value| pairs_from_object(&self.inner, value))
            .unwrap_or_default();
        let line_ends = dict
            .get(b"LE")
            .ok()
            .and_then(|value| resolved_array_owned(&self.inner, value))
            .and_then(|items| {
                let names: Vec<String> = items
                    .iter()
                    .map(|item| item.as_name().ok().map(crate::document::decode_pdf_name))
                    .collect::<Option<Vec<_>>>()?;
                match (names.first(), names.get(1)) {
                    (Some(start), Some(end)) => {
                        Some((LineEnding::from_pdf(start), LineEnding::from_pdf(end)))
                    }
                    _ => None,
                }
            });
        let has_appearance = dict
            .get(b"AP")
            .ok()
            .and_then(|v| crate::document::resolved_dict_owned(&self.inner, v))
            .and_then(|ap| ap.get(b"N").ok().cloned())
            .is_some();
        let mut record = AnnotationRecord {
            id,
            page,
            kind,
            subtype,
            rect,
            author,
            contents,
            modified,
            subject,
            name,
            color,
            fill,
            opacity,
            width,
            quad_points,
            ink_points,
            line_endpoints,
            points,
            line_ends,
            has_appearance,
            summary: String::new(),
        };
        record.summary = summary_of(&record);
        record
    }

    /// Edit an existing annotation in place.
    ///
    /// Editing an annotation invalidates any document signature; callers
    /// surface that warning rather than silently rewriting signed content.
    ///
    /// # Errors
    /// Usage error for an empty patch, invalid values, an unknown handle, or
    /// an out-of-range replacement rectangle.
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "editing validates and applies one coherent set of annotation properties"
    )]
    pub fn update_annotation(&mut self, id: AnnotationId, patch: &AnnotationPatch) -> Result<()> {
        if patch.is_empty() {
            return Err(usage("annotation edit needs at least one changed field"));
        }
        if let Some(rect) = patch.rect {
            checked_target_rect(rect)?;
        }
        for color in [patch.color, patch.fill].into_iter().flatten() {
            for component in color {
                if !component.is_finite() || !(0.0..=1.0).contains(&component) {
                    return Err(usage(
                        "annotation colour components must be finite and between 0 and 1",
                    ));
                }
            }
        }
        if let Some(((x1, y1), (x2, y2))) = patch.line_endpoints {
            if ![x1, y1, x2, y2].iter().all(|value| value.is_finite()) {
                return Err(usage("line endpoints must be finite numbers"));
            }
        }
        for value in [patch.opacity.unwrap_or(1.0), patch.width.unwrap_or(1.0)] {
            if !value.is_finite() {
                return Err(usage("annotation opacity and width must be finite"));
            }
        }
        if let Some(opacity) = patch.opacity {
            if !(0.0..=1.0).contains(&opacity) {
                return Err(usage("annotation opacity must be between 0 and 1"));
            }
        }
        if let Some(width) = patch.width {
            if width <= 0.0 || width > 100.0 {
                return Err(usage("annotation width must be between 0 and 100 points"));
            }
        }
        let dict =
            annotation_object(&self.inner, id).ok_or_else(|| usage("annotation was not found"))?;
        let width_bs = patch.width.map(|width| {
            let mut bs = dict
                .get(b"BS")
                .ok()
                .and_then(|v| crate::document::resolved_dict_owned(&self.inner, v))
                .unwrap_or_default();
            bs.set(b"W", real_object(width));
            bs.set(b"S", name("S"));
            bs
        });
        let target = self
            .inner
            .objects
            .get_mut(&id.to_object_id())
            .and_then(|object| object.as_dict_mut().ok())
            .ok_or_else(|| usage("annotation object could not be updated"))?;
        if let Some(rect) = patch.rect {
            target.set(b"Rect", crate::form_appearance::rect_object(rect));
        }
        if let Some(author) = &patch.author {
            if author.is_empty() {
                target.remove(b"T");
            } else {
                target.set(b"T", text_object(author));
            }
        }
        if let Some(contents) = &patch.contents {
            if contents.is_empty() {
                target.remove(b"Contents");
            } else {
                target.set(b"Contents", text_object(contents));
            }
        }
        if let Some(subject) = &patch.subject {
            if subject.is_empty() {
                target.remove(b"Subj");
            } else {
                target.set(b"Subj", text_object(subject));
            }
        }
        if let Some(color) = patch.color {
            target.set(b"C", color_object(color));
        }
        if let Some(fill) = patch.fill {
            target.set(b"IC", color_object(fill));
        }
        if let Some(opacity) = patch.opacity {
            target.set(b"CA", real_object(opacity));
        }
        if let Some((start, end)) = patch.line_endpoints {
            target.set(b"L", point_array(&[start, end]));
        }
        if let (Some(width), Some(bs)) = (patch.width, width_bs) {
            target.set(b"BS", Object::Dictionary(bs));
            target.set(
                b"Border",
                Object::Array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    real_object(width),
                ]),
            );
        }
        target.set(b"M", Object::string_literal(pdf_timestamp()));
        self.touch();
        Ok(())
    }

    /// Move and/or resize an annotation, updating all dependent geometry.
    ///
    /// `/Rect`, `/L`, `/QuadPoints`, `/InkList`, `/Vertices` and the normal
    /// appearance are all rewritten so a moved line, markup, freehand stroke
    /// or polygon keeps its visual shape. Image-backed stamps keep their
    /// stored image `XObject`; the viewer rescales the appearance to the new
    /// rectangle as required by the PDF specification.
    ///
    /// Degenerate source geometry is handled without dividing by zero: an
    /// axis whose stored `/Rect` dimension is zero maps by translation into
    /// the target rectangle (and non-finite source coordinates leave the
    /// point unchanged), and every written number is checked to stay finite,
    /// so `/Rect`, `/InkList`, `/QuadPoints`, `/Vertices`, `/L` and the
    /// appearance stream can never contain NaN or infinity.
    ///
    /// # Errors
    /// Usage error for an unknown handle, a non-finite or degenerate target
    /// rectangle, or a snapshot/appearance failure.
    pub fn retarget_annotation(&mut self, id: AnnotationId, rect: PageBox) -> Result<()> {
        let rect = checked_target_rect(rect)?;
        let record = self
            .annotation(id)?
            .ok_or_else(|| usage("annotation was not found"))?;
        let source = record.rect;
        let source_width = source.x2 - source.x1;
        let source_height = source.y2 - source.y1;
        // Each axis maps independently; degenerate dimensions translate
        // instead of dividing by zero (see `axis_mapping`).
        let (base_x, scale_x) = axis_mapping(source.x1, source_width, rect.x1, rect.width());
        let (base_y, scale_y) = axis_mapping(source.y1, source_height, rect.y1, rect.height());
        let map = |point: (f64, f64)| {
            (
                pdf_real_or(rect.x1 + (point.0 - base_x) * scale_x, rect.x1),
                pdf_real_or(rect.y1 + (point.1 - base_y) * scale_y, rect.y1),
            )
        };
        let line_endpoints: Vec<(f64, f64)> =
            record.line_endpoints.iter().map(|p| map(*p)).collect();
        let points: Vec<(f64, f64)> = record.points.iter().map(|p| map(*p)).collect();
        let quad_points: Vec<(f64, f64)> = record.quad_points.iter().map(|p| map(*p)).collect();
        let strokes: Vec<Vec<(f64, f64)>> = record
            .ink_points
            .iter()
            .map(|stroke| stroke.iter().map(|p| map(*p)).collect())
            .collect();
        let has_image_appearance = self.annotation_has_image_appearance(id);
        let mut spec = spec_from_record(&record);
        spec.rect = rect;
        spec.line_endpoints = if line_endpoints.len() == 2 {
            Some((line_endpoints[0], line_endpoints[1]))
        } else {
            None
        };
        spec.points.clone_from(&points);
        spec.strokes.clone_from(&strokes);
        let target = self
            .inner
            .objects
            .get_mut(&id.to_object_id())
            .and_then(|object| object.as_dict_mut().ok())
            .ok_or_else(|| usage("annotation object could not be updated"))?;
        target.set(b"Rect", crate::form_appearance::rect_object(rect));
        if !line_endpoints.is_empty() {
            target.set(b"L", point_array(&line_endpoints));
        }
        if !quad_points.is_empty() {
            target.set(
                b"QuadPoints",
                Object::Array(
                    quad_points
                        .iter()
                        .flat_map(|(x, y)| [real_object(*x), real_object(*y)])
                        .collect(),
                ),
            );
        }
        if !points.is_empty() {
            target.set(b"Vertices", point_array(&points));
        }
        if !strokes.is_empty() {
            target.set(
                b"InkList",
                Object::Array(strokes.iter().map(|stroke| point_array(stroke)).collect()),
            );
        }
        target.set(b"M", Object::string_literal(pdf_timestamp()));
        if !has_image_appearance {
            let spans = spans_from_quads(&quad_points);
            attach_appearance(self, id.to_object_id(), &spec, rect, &spans)?;
        }
        self.touch();
        Ok(())
    }

    fn annotation_has_image_appearance(&self, id: AnnotationId) -> bool {
        let Some(dict) = annotation_object(&self.inner, id) else {
            return false;
        };
        let Some(ap) = dict
            .get(b"AP")
            .ok()
            .and_then(|value| crate::document::resolved_dict_owned(&self.inner, value))
        else {
            return false;
        };
        let Some(normal) = ap.get(b"N").ok() else {
            return false;
        };
        let Some(normal_id) = normal.as_reference().ok() else {
            return false;
        };
        let Some(resources) = self
            .inner
            .objects
            .get(&normal_id)
            .and_then(|object| object.as_dict().ok())
            .and_then(|dict| dict.get(b"Resources").ok())
            .and_then(|value| crate::document::resolved_dict_owned(&self.inner, value))
        else {
            return false;
        };
        let Some(xobjects) = resources.get(b"XObject").ok() else {
            return false;
        };
        crate::document::resolved_dict_owned(&self.inner, xobjects)
            .is_some_and(|dict| dict.get(b"Im0").is_ok())
    }

    /// Delete an annotation and unlink it from its page.
    ///
    /// # Errors
    /// Usage error when the handle is unknown.
    pub fn delete_annotation(&mut self, id: AnnotationId) -> Result<()> {
        let Some((_, page_id)) = page_of_annotation(&self.inner, id) else {
            return Err(usage("annotation was not found"));
        };
        remove_from_page(self, page_id, id.to_object_id())?;
        self.inner.objects.remove(&id.to_object_id());
        self.touch();
        Ok(())
    }

    /// Permanently apply a removable whiteout through the redaction pipeline.
    ///
    /// This is destructive: it rasterises the affected page, removes every
    /// annotation in the document, and scrubs hidden structures. Callers must
    /// obtain explicit confirmation first. The undo history must be cleared
    /// because the result cannot be reversed.
    ///
    /// # Errors
    /// Usage error for an unknown handle, a non-whiteout annotation, or
    /// missing confirmation; redaction errors for a page that cannot be
    /// rendered or rewritten.
    pub fn apply_whiteout_annotation(
        &mut self,
        id: AnnotationId,
        confirmed: bool,
    ) -> Result<RedactionSummary> {
        if !confirmed {
            return Err(usage(
                "permanent whiteout requires explicit destructive confirmation",
            ));
        }
        let record = self
            .annotation(id)?
            .ok_or_else(|| usage("whiteout annotation was not found"))?;
        if record.kind != AnnotationType::Whiteout {
            return Err(usage(
                "only a whiteout annotation can be applied permanently",
            ));
        }
        apply_permanent_whiteout(self, record.page, record.rect)
    }
}

/// Count annotations per kind for a compact inventory summary.
#[must_use]
pub fn count_by_kind(records: &[AnnotationRecord]) -> Vec<(AnnotationType, usize)> {
    let mut used = HashSet::new();
    let mut out = Vec::new();
    for record in records {
        if used.insert(record.kind) {
            let count = records.iter().filter(|r| r.kind == record.kind).count();
            out.push((record.kind, count));
        }
    }
    out.sort_by_key(|(kind, _)| *kind);
    out
}

#[cfg(test)]
mod tests {
    use super::{
        AnnotationFilter, AnnotationId, AnnotationPatch, AnnotationSpec, AnnotationType,
        LineEnding, count_by_kind, format_timestamp,
    };
    use crate::Document;
    use crate::model::PageBox;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn fixture(pages: u32) -> Vec<u8> {
        crate::test_support::text_pdf(pages, "Approved")
    }

    #[test]
    fn timestamps_are_stable_and_well_formed() {
        let value = format_timestamp(0);
        assert!(value.starts_with("D:19700101000000"));
        assert_ne!(value, format_timestamp(86_400));
    }

    #[test]
    fn every_annotation_type_round_trips_its_pdf_structure() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&fixture(1), None)?;
        let rect = PageBox {
            x1: 20.0,
            y1: 700.0,
            x2: 120.0,
            y2: 740.0,
        };
        let types = [
            AnnotationType::Text,
            AnnotationType::Stamp,
            AnnotationType::Highlight,
            AnnotationType::Underline,
            AnnotationType::StrikeOut,
            AnnotationType::Ink,
            AnnotationType::Square,
            AnnotationType::Circle,
            AnnotationType::Line,
            AnnotationType::Polygon,
            AnnotationType::Polyline,
            AnnotationType::Whiteout,
        ];
        for kind in types {
            let mut spec = AnnotationSpec::new(kind, 1, rect)
                .with_author("Tester")
                .with_contents(format!("{kind:?} note"))
                .with_color([0.1, 0.2, 0.3])
                .with_opacity(0.75)
                .with_width(2.0)
                .with_text("Approved");
            if kind == AnnotationType::Ink {
                spec = spec.with_strokes(vec![vec![(20.0, 700.0), (40.0, 710.0), (60.0, 705.0)]]);
            }
            if matches!(kind, AnnotationType::Polygon | AnnotationType::Polyline) {
                spec = spec.with_points(vec![(20.0, 700.0), (60.0, 710.0), (80.0, 730.0)]);
            }
            if kind == AnnotationType::Line {
                spec = spec.with_line_ends(LineEnding::None, LineEnding::OpenArrow);
            }
            let id = doc.add_annotation(&spec)?;
            let record = doc.annotation(id)?.ok_or("annotation missing")?;
            assert_eq!(record.kind, kind);
            assert_eq!(record.page, 1);
            assert_eq!(record.author.as_deref(), Some("Tester"));
            assert!((record.opacity - 0.75).abs() < 1.0e-6);
            assert!(record.has_appearance, "{kind:?} needs an appearance stream");
        }
        let all = doc.annotation_inventory(&AnnotationFilter::new())?;
        assert_eq!(all.len(), types.len());
        assert_eq!(count_by_kind(&all).len(), types.len());
        Ok(())
    }

    #[test]
    fn markup_anchors_to_real_text_and_errors_for_missing_phrase() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&fixture(1), None)?;
        let spec = AnnotationSpec::new(
            AnnotationType::Highlight,
            1,
            PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
            },
        )
        .with_text("Approved");
        let id = doc.add_annotation(&spec)?;
        let record = doc.annotation(id)?.ok_or("markup missing")?;
        assert_eq!(record.quad_points.len(), 4);
        assert!(record.rect.width() > 0.0);
        let missing = AnnotationSpec::new(
            AnnotationType::Highlight,
            1,
            PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
            },
        )
        .with_text("not present anywhere");
        assert!(doc.add_annotation(&missing).is_err());
        Ok(())
    }

    #[test]
    fn edit_delete_and_filter_work_on_reopened_documents() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&fixture(2), None)?;
        let rect = PageBox {
            x1: 10.0,
            y1: 10.0,
            x2: 60.0,
            y2: 50.0,
        };
        let _id = doc.add_annotation(
            &AnnotationSpec::new(AnnotationType::Text, 2, rect)
                .with_author("Alice")
                .with_contents("review me"),
        )?;
        let bytes = doc.to_bytes()?;
        let mut reopened = Document::open_from_bytes(&bytes, None)?;
        let filter = AnnotationFilter::new()
            .with_page(2)
            .with_author("ali")
            .with_text("review");
        let found = reopened.annotation_inventory(&filter)?;
        assert_eq!(found.len(), 1);
        let found_id = found[0].id;
        reopened.update_annotation(
            found_id,
            &AnnotationPatch::new()
                .with_contents("done")
                .with_rect(PageBox {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 30.0,
                    y2: 30.0,
                }),
        )?;
        let after = reopened.annotation(found_id)?.ok_or("annotation missing")?;
        assert_eq!(after.contents.as_deref(), Some("done"));
        assert!((after.rect.x2 - 30.0).abs() < 1.0e-6);
        reopened.delete_annotation(found_id)?;
        assert!(reopened.annotation(found_id)?.is_none());
        assert!(
            reopened
                .annotation_inventory(&AnnotationFilter::new())?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn handles_are_plain_data() {
        let id = AnnotationId {
            object: 7,
            generation: 0,
        };
        assert_eq!(id.object_number(), 7);
        assert_eq!(id.generation_number(), 0);
    }

    fn set_rect_values(
        doc: &mut Document,
        object_id: lopdf::ObjectId,
        values: [f32; 4],
    ) -> TestResult<()> {
        let object = doc
            .inner
            .objects
            .get_mut(&object_id)
            .ok_or("annotation object missing")?;
        let dict = object
            .as_dict_mut()
            .map_err(|_| "annotation object is not a dictionary")?;
        dict.set(
            b"Rect",
            lopdf::Object::Array(values.iter().map(|v| lopdf::Object::Real(*v)).collect()),
        );
        Ok(())
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one regression covers the zero-height, zero-size, and non-finite source cases"
    )]
    fn retarget_maps_degenerate_source_geometry_without_nan() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&fixture(1), None)?;
        let rect = PageBox {
            x1: 10.0,
            y1: 690.0,
            x2: 120.0,
            y2: 715.0,
        };
        let stroke = vec![(20.0, 700.0), (60.0, 705.0), (110.0, 700.0)];
        let id = doc.add_annotation(
            &AnnotationSpec::new(AnnotationType::Ink, 1, rect).with_strokes(vec![stroke.clone()]),
        )?;
        let object_id = id.to_object_id();

        // Phase 1: a zero-height `/Rect` (a perfectly horizontal drag).
        set_rect_values(&mut doc, object_id, [20.0, 700.0, 110.0, 700.0])?;
        let moved = PageBox {
            x1: 40.0,
            y1: 600.0,
            x2: 140.0,
            y2: 650.0,
        };
        doc.retarget_annotation(id, moved)?;
        let record = doc.annotation(id)?.ok_or("annotation missing")?;
        assert_eq!(record.rect, moved);
        assert!(record.rect.width() > 0.0 && record.rect.height() > 0.0);
        assert_eq!(record.ink_points.len(), 1);
        assert_eq!(record.ink_points[0].len(), stroke.len());
        for (index, (x, y)) in record.ink_points[0].iter().enumerate() {
            let (source_x, source_y) = stroke[index];
            // The horizontal axis scales; the zero-height axis maps by
            // translation instead of dividing by zero.
            let expected_x = moved.x1 + (source_x - 20.0) * (moved.width() / 90.0);
            let expected_y = moved.y1 + (source_y - 700.0);
            assert!((x - expected_x).abs() < 0.01, "x {x} != {expected_x}");
            assert!((y - expected_y).abs() < 0.01, "y {y} != {expected_y}");
        }

        // Phase 2: a zero width and height (as if `/Rect` were missing).
        set_rect_values(&mut doc, object_id, [50.0, 700.0, 50.0, 700.0])?;
        let resized = PageBox {
            x1: 10.0,
            y1: 500.0,
            x2: 60.0,
            y2: 540.0,
        };
        doc.retarget_annotation(id, resized)?;
        let record = doc.annotation(id)?.ok_or("annotation missing")?;
        assert_eq!(record.rect, resized);
        assert!(
            record
                .ink_points
                .iter()
                .flatten()
                .all(|(x, y)| x.is_finite() && y.is_finite())
        );

        // Phase 3: non-finite source coordinates normalise to identity.
        set_rect_values(&mut doc, object_id, [f32::NAN, 700.0, 110.0, f32::NAN])?;
        let final_rect = PageBox {
            x1: 30.0,
            y1: 400.0,
            x2: 90.0,
            y2: 430.0,
        };
        doc.retarget_annotation(id, final_rect)?;
        let record = doc.annotation(id)?.ok_or("annotation missing")?;
        assert_eq!(record.rect, final_rect);
        assert!(
            record
                .ink_points
                .iter()
                .flatten()
                .all(|(x, y)| x.is_finite() && y.is_finite())
        );

        // Nothing non-finite may reach the serialised file.
        let bytes = doc.to_bytes()?;
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("NaN"), "no NaN may reach the file");
        assert!(!text.contains("Infinity"), "no infinity may reach the file");
        let parsed = lopdf::Document::load_mem(&bytes)?;
        let annot = parsed
            .objects
            .get(&object_id)
            .and_then(|object| object.as_dict().ok())
            .ok_or("annotation object missing after save")?;
        let stored_rect = annot
            .get(b"Rect")
            .ok()
            .and_then(|value| value.as_array().ok())
            .ok_or("no /Rect")?;
        assert_eq!(stored_rect.len(), 4);
        for value in stored_rect {
            match value {
                lopdf::Object::Real(v) => assert!(v.is_finite(), "non-finite /Rect value"),
                lopdf::Object::Integer(_) => {}
                other => return Err(format!("unexpected /Rect value {other:?}").into()),
            }
        }
        let ink_list = annot
            .get(b"InkList")
            .ok()
            .and_then(|value| value.as_array().ok())
            .ok_or("no /InkList")?;
        for stroke_values in ink_list {
            let items = stroke_values
                .as_array()
                .map_err(|_| "InkList stroke is not an array")?;
            for value in items {
                match value {
                    lopdf::Object::Real(v) => assert!(v.is_finite(), "non-finite /InkList value"),
                    lopdf::Object::Integer(_) => {}
                    other => return Err(format!("unexpected /InkList value {other:?}").into()),
                }
            }
        }
        let ap = annot
            .get(b"AP")
            .ok()
            .and_then(|value| value.as_dict().ok())
            .ok_or("no /AP")?;
        let normal_id = ap
            .get(b"N")
            .ok()
            .and_then(|value| value.as_reference().ok())
            .ok_or("no normal appearance reference")?;
        let stream = parsed
            .objects
            .get(&normal_id)
            .and_then(|object| object.as_stream().ok())
            .ok_or("normal appearance is not a stream")?;
        let content = String::from_utf8_lossy(&stream.content);
        assert!(
            !content.contains("NaN"),
            "appearance contains NaN: {content}"
        );

        let reopened = Document::open_from_bytes(&bytes, None)?;
        let record = reopened.annotation(id)?.ok_or("annotation lost")?;
        assert_eq!(record.rect, final_rect);
        assert!(
            record
                .ink_points
                .iter()
                .flatten()
                .all(|(x, y)| x.is_finite() && y.is_finite())
        );
        Ok(())
    }
}
