//! Plain-data annotation drafts and tool selection shared by the GUI and
//! tests. No PDF objects are touched here; [`super::ops`] turns a draft into
//! a real standard annotation through the engine.

use std::path::PathBuf;

use mpdfu_engine::{AnnotationSpec, AnnotationType, LineEnding, PageBox};
use mpdfu_runtime::{MpdfuError, Result};

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Tool selected in the annotation palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnnotationTool {
    /// Sticky note.
    Note,
    /// Built-in or custom stamp.
    Stamp,
    /// Text highlight.
    Highlight,
    /// Text underline.
    Underline,
    /// Text strikethrough.
    StrikeOut,
    /// Pencil/freehand ink.
    Pencil,
    /// Rectangle.
    Rectangle,
    /// Ellipse.
    Ellipse,
    /// Line.
    Line,
    /// Arrow (a line with an open arrow head).
    Arrow,
    /// Removable whiteout.
    Whiteout,
}

impl AnnotationTool {
    /// The standard PDF annotation kind this tool creates.
    #[must_use]
    pub const fn kind(self) -> AnnotationType {
        match self {
            Self::Note => AnnotationType::Text,
            Self::Stamp => AnnotationType::Stamp,
            Self::Highlight => AnnotationType::Highlight,
            Self::Underline => AnnotationType::Underline,
            Self::StrikeOut => AnnotationType::StrikeOut,
            Self::Pencil => AnnotationType::Ink,
            Self::Rectangle => AnnotationType::Square,
            Self::Ellipse => AnnotationType::Circle,
            Self::Line | Self::Arrow => AnnotationType::Line,
            Self::Whiteout => AnnotationType::Whiteout,
        }
    }

    /// Stable short identifier used in inventory exports.
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Stamp => "stamp",
            Self::Highlight => "highlight",
            Self::Underline => "underline",
            Self::StrikeOut => "strikethrough",
            Self::Pencil => "pencil",
            Self::Rectangle => "rectangle",
            Self::Ellipse => "ellipse",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Whiteout => "whiteout",
        }
    }

    /// Every tool, in palette order.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::Note,
            Self::Stamp,
            Self::Highlight,
            Self::Underline,
            Self::StrikeOut,
            Self::Pencil,
            Self::Rectangle,
            Self::Ellipse,
            Self::Line,
            Self::Arrow,
            Self::Whiteout,
        ]
    }
}

/// Where a stamp's visible content comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StampMode {
    /// One of the built-in text stamps drawn by this toolkit.
    #[default]
    BuiltIn,
    /// Caller-supplied stamp text.
    CustomText,
    /// Caller-supplied PNG or JPEG image.
    CustomImage,
}

/// Built-in text stamp labels (drawn as our own appearance streams).
#[must_use]
pub const fn builtin_stamps() -> &'static [&'static str] {
    &["Approved", "Draft", "Confidential", "Reviewed", "Final"]
}

/// All authorable properties of one annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationDraft {
    /// Selected tool.
    pub tool: AnnotationTool,
    /// Stamp source, meaningful only for [`AnnotationTool::Stamp`].
    pub stamp_mode: StampMode,
    /// Built-in stamp label.
    pub builtin_stamp: String,
    /// 1-based target page.
    pub page: u32,
    /// Placement in page coordinates.
    pub rect: PageBox,
    /// Author written to `/T`.
    pub author: String,
    /// Text written to `/Contents`.
    pub contents: String,
    /// Stroke colour.
    pub color: [f64; 3],
    /// Interior colour for shapes.
    pub fill: [f64; 3],
    /// Opacity in `0.0..=1.0`.
    pub opacity: f64,
    /// Stroke width in points.
    pub width: f64,
    /// Custom stamp text.
    pub stamp_text: String,
    /// Optional local stamp image path (never accessed over the network).
    pub image_path: Option<PathBuf>,
    /// Bytes of the stamp image, read locally by the caller when chosen.
    pub image_bytes: Option<Vec<u8>>,
    /// Phrase to anchor text markup to.
    pub markup_text: String,
    /// Zero-based phrase occurrence to anchor.
    pub occurrence: usize,
    /// Freehand strokes in page coordinates.
    pub strokes: Vec<Vec<(f64, f64)>>,
    /// Explicit line endpoints captured from a drag, when available.
    pub line_endpoints: Option<((f64, f64), (f64, f64))>,
    /// Explicit modification date (PDF date string), when deterministic
    /// output is wanted.
    pub modified: Option<String>,
}

impl AnnotationDraft {
    /// A draft with neutral defaults for `tool`, `page`, and `rect`.
    #[must_use]
    pub fn new(tool: AnnotationTool, page: u32, rect: PageBox) -> Self {
        Self {
            tool,
            stamp_mode: StampMode::BuiltIn,
            builtin_stamp: "Draft".to_owned(),
            page,
            rect,
            author: String::new(),
            contents: String::new(),
            color: [0.85, 0.2, 0.15],
            fill: [0.0, 0.0, 0.0],
            opacity: 1.0,
            width: 2.0,
            stamp_text: String::new(),
            image_path: None,
            image_bytes: None,
            markup_text: String::new(),
            occurrence: 0,
            strokes: Vec::new(),
            line_endpoints: None,
            modified: None,
        }
    }

    /// Validate the draft before any engine object is written.
    ///
    /// # Errors
    /// Usage error for invalid numbers, geometry, or a missing kind-specific
    /// input (markup phrase, stamp text or image, freehand strokes).
    pub fn validate(&self) -> Result<()> {
        if self.page == 0 {
            return Err(usage("annotation page numbers start at 1"));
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
                return Err(usage("annotation placement and properties must be finite"));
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
        for color in [self.color, self.fill] {
            for component in color {
                if !component.is_finite() || !(0.0..=1.0).contains(&component) {
                    return Err(usage("annotation colours must be between 0 and 1"));
                }
            }
        }
        match self.tool {
            AnnotationTool::Highlight | AnnotationTool::Underline | AnnotationTool::StrikeOut => {
                if self.markup_text.trim().is_empty() {
                    return Err(usage("text markup needs a phrase to anchor to real text"));
                }
            }
            AnnotationTool::Stamp => match self.stamp_mode {
                StampMode::BuiltIn => {
                    if self.builtin_stamp.trim().is_empty() {
                        return Err(usage("a built-in stamp needs a label"));
                    }
                }
                StampMode::CustomText => {
                    if self.stamp_text.trim().is_empty() {
                        return Err(usage("a custom text stamp needs text"));
                    }
                }
                StampMode::CustomImage => {
                    if self.image_bytes.as_deref().unwrap_or_default().is_empty() {
                        return Err(usage("a custom image stamp needs a local PNG or JPEG file"));
                    }
                }
            },
            AnnotationTool::Pencil => {
                if !self.strokes.iter().any(|stroke| stroke.len() >= 2) {
                    return Err(usage(
                        "freehand drawing needs a stroke of at least two points",
                    ));
                }
            }
            _ => {
                if self.rect.width() <= 0.0 || self.rect.height() <= 0.0 {
                    return Err(usage(
                        "annotation placement needs a positive width and height",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Build the engine spec. The engine performs the final validation and
    /// resolves markup anchors against real page text.
    ///
    /// Degenerate freehand bounds (a perfectly horizontal or vertical drag,
    /// so a zero width or height) are inflated to the engine's documented
    /// minimum extent so the resulting rectangle always has positive
    /// dimensions; the sampled stroke points themselves are never changed.
    #[must_use]
    pub fn spec(&self) -> AnnotationSpec {
        let rect = if self.tool == AnnotationTool::Pencil {
            mpdfu_engine::inflate_to_minimum(self.rect, mpdfu_engine::MIN_ANNOTATION_EXTENT)
                .unwrap_or(self.rect)
        } else {
            self.rect
        };
        let mut spec = AnnotationSpec::new(self.tool.kind(), self.page, rect)
            .with_opacity(self.opacity)
            .with_width(self.width);
        if !self.author.is_empty() {
            spec = spec.with_author(self.author.clone());
        }
        if !self.contents.is_empty() {
            spec = spec.with_contents(self.contents.clone());
        }
        if let Some(modified) = &self.modified {
            spec = spec.with_modified(modified.clone());
        }
        match self.tool {
            AnnotationTool::Note => {
                spec = spec.with_fill([1.0, 0.85, 0.3]);
            }
            AnnotationTool::Stamp => match self.stamp_mode {
                StampMode::BuiltIn => {
                    spec = spec
                        .with_text(self.builtin_stamp.clone())
                        .with_stamp_name(self.builtin_stamp.clone())
                        .with_color([0.0, 0.0, 0.0]);
                }
                StampMode::CustomText => {
                    spec = spec
                        .with_text(self.stamp_text.clone())
                        .with_color(self.color);
                }
                StampMode::CustomImage => {
                    if let Some(bytes) = self.image_bytes.clone() {
                        spec = spec.with_image(bytes);
                    }
                    spec = spec.with_text(self.stamp_text.clone());
                }
            },
            AnnotationTool::Highlight | AnnotationTool::Underline | AnnotationTool::StrikeOut => {
                spec = spec
                    .with_text(self.markup_text.clone())
                    .with_color(self.color)
                    .with_occurrence(self.occurrence);
            }
            AnnotationTool::Pencil => {
                spec = spec
                    .with_color(self.color)
                    .with_strokes(self.strokes.clone());
            }
            AnnotationTool::Rectangle | AnnotationTool::Ellipse => {
                spec = spec
                    .with_color(self.color)
                    .with_fill(self.fill)
                    .with_opacity(self.opacity);
            }
            AnnotationTool::Line => {
                let (start, end) = self
                    .line_endpoints
                    .unwrap_or(((self.rect.x1, self.rect.y1), (self.rect.x2, self.rect.y2)));
                spec = spec.with_color(self.color).with_line_endpoints(start, end);
            }
            AnnotationTool::Arrow => {
                let (start, end) = self
                    .line_endpoints
                    .unwrap_or(((self.rect.x1, self.rect.y1), (self.rect.x2, self.rect.y2)));
                spec = spec
                    .with_color(self.color)
                    .with_line_ends(LineEnding::None, LineEnding::OpenArrow)
                    .with_line_endpoints(start, end);
            }
            AnnotationTool::Whiteout => {
                spec = spec.with_fill([1.0, 1.0, 1.0]).with_color([1.0, 1.0, 1.0]);
            }
        }
        spec
    }
}
