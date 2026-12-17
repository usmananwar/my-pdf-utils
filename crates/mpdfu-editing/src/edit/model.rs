//! Plain-data request and result types for in-place editing.

use std::path::PathBuf;

use mpdfu_engine::{FontRequest, PageBox, PageGeometry};
use serde::{Deserialize, Serialize};

/// Maximum undo checkpoints kept per document session.
///
/// The workspace guarantees at least 50 steps; the cap bounds memory use by
/// keeping only the exact page-content spans each command changed.
pub const MAX_EDIT_HISTORY: usize = 64;

/// Which tool is active in the editor canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum EditTool {
    /// Select and edit existing text runs.
    #[default]
    Text,
    /// Insert a new text box.
    InsertText,
    /// Insert an image file.
    InsertImage,
    /// Select and manipulate objects.
    Select,
}

/// How a page-geometry change is scoped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GeometryScope {
    /// Apply to the selected page only.
    #[default]
    Selected,
    /// Apply to every page in the document.
    All,
}

/// Page selection for a geometry operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageSelection {
    /// A single 1-based page.
    One(u32),
    /// An explicit list of 1-based pages.
    List(Vec<u32>),
    /// Every page.
    All,
}

impl PageSelection {
    /// Resolve the selection against a page count (1-based, deduplicated,
    /// ascending).
    #[must_use]
    pub fn resolve(&self, page_count: u32) -> Vec<u32> {
        match self {
            Self::One(page) => vec![*page],
            Self::List(pages) => {
                let mut out: Vec<u32> = pages
                    .iter()
                    .copied()
                    .filter(|p| *p >= 1 && *p <= page_count)
                    .collect();
                out.sort_unstable();
                out.dedup();
                out
            }
            Self::All => (1..=page_count).collect(),
        }
    }
}

/// Local image source for an insertion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageSource {
    /// A local PNG/JPEG file path.
    Path(PathBuf),
    /// Raw PNG/JPEG bytes.
    Bytes(Vec<u8>),
}

/// Styling applied to new or restyled text.
///
/// `None` means "keep the value from the existing run" when editing, or the
/// documented default (Helvetica, 12 pt, black) when inserting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TextStyle {
    /// Font family/style, or `None` to keep the current font.
    pub font: Option<FontRequest>,
    /// Font size in points.
    pub size: Option<f64>,
    /// RGB colour in `0.0..=1.0`.
    pub color: Option<[f64; 3]>,
}

impl TextStyle {
    /// No overrides.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the font family/style.
    #[must_use]
    pub fn font(mut self, font: FontRequest) -> Self {
        self.font = Some(font);
        self
    }

    /// Set the size.
    #[must_use]
    pub fn size(mut self, size: f64) -> Self {
        self.size = Some(size);
        self
    }

    /// Set the colour.
    #[must_use]
    pub fn color(mut self, color: [f64; 3]) -> Self {
        self.color = Some(color);
        self
    }
}

/// One editing command. Every mutating variant is reversible by the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EditCommand {
    /// Replace the text and/or style of one existing text run.
    EditText {
        /// 1-based page.
        page: u32,
        /// Object id from [`mpdfu_engine::PageEditInfo`].
        id: String,
        /// Replacement plain text.
        text: String,
        /// Style overrides.
        style: TextStyle,
    },
    /// Insert a text box at an absolute page-space rectangle.
    InsertText {
        /// 1-based page.
        page: u32,
        /// Target rectangle.
        bounds: PageBox,
        /// Text to draw.
        text: String,
        /// Style (defaults are applied for absent fields).
        style: TextStyle,
    },
    /// Insert an image at an absolute page-space rectangle.
    InsertImage {
        /// 1-based page.
        page: u32,
        /// Target rectangle.
        bounds: PageBox,
        /// Image source.
        image: ImageSource,
    },
    /// Move objects by a page-space delta.
    Move {
        /// 1-based page.
        page: u32,
        /// Object ids.
        ids: Vec<String>,
        /// Horizontal delta in points.
        dx: f64,
        /// Vertical delta in points.
        dy: f64,
    },
    /// Resize objects about their centres.
    Resize {
        /// 1-based page.
        page: u32,
        /// Object ids.
        ids: Vec<String>,
        /// Horizontal scale factor.
        sx: f64,
        /// Vertical scale factor.
        sy: f64,
    },
    /// Delete objects.
    Delete {
        /// 1-based page.
        page: u32,
        /// Object ids.
        ids: Vec<String>,
    },
    /// Set media box, crop box, and rotation on selected pages.
    SetGeometry {
        /// Pages to change.
        pages: PageSelection,
        /// Geometry values; `None` fields are untouched.
        geometry: PageGeometry,
    },
}

/// Outcome of one applied editing command.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditOutcome {
    /// Number of objects added, removed, or changed.
    pub changed_objects: usize,
    /// Font substitutions used by the command.
    pub substitutions: Vec<String>,
    /// Loss or limitation notes to surface to the user.
    pub warnings: Vec<String>,
}

impl EditOutcome {
    /// Append all notices (substitutions first, then warnings).
    #[must_use]
    pub fn notices(&self) -> Vec<String> {
        let mut out = self.substitutions.clone();
        out.extend(self.warnings.iter().cloned());
        out
    }
}

/// Outcome of an explicit save.
#[derive(Debug, Clone, PartialEq)]
pub struct SaveOutcome {
    /// Path written.
    pub path: PathBuf,
    /// Loss or limitation notes to surface to the user.
    pub warnings: Vec<String>,
    /// Size of the written file in bytes.
    pub bytes: u64,
}
