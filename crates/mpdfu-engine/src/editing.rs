//! Additive, in-place page-layout editing on [`Document`].
//!
//! This module is the engine half of the editing workspace. It never reflows
//! a document: a page is treated as a fixed canvas of independent operators.
//! Editing works by replacing the exact byte span of the operators that draw
//! one object, so every byte outside the intended region is preserved. That
//! is what makes a move, resize, restyle, or delete leave surrounding content
//! pixel-identical on reopen.
//!
//! The supported object families are deliberately narrow and documented in
//! `docs/edit.md`:
//!
//! - text blocks (`BT`..`ET`) using `Tj`, `TJ`, `'`, and `"`, plus the common
//!   text-state operators (`Tf`, `Tm`, `Td`, `TD`, `T*`, `rg`, `g`, `k`);
//! - image `XObject` placements (`cm` + `Do`) with `DeviceGray`/`DeviceRGB`
//!   streams; vector path objects (`re`, `m`, `l`, `c`, `h` with a paint
//!   operator);
//! - structurally stored page boxes (`MediaBox`, `CropBox`) and `/Rotate`.
//!
//! Text inside form `XObject`s, Type 0/CID text with unmappable encodings,
//! inline images, and glyph outlines are reported as non-editable instead of
//! being corrupted. Every mutation returns an [`EditTransaction`] whose page
//! snapshots and geometry changes can be applied or reverted, giving the
//! domain layer exact, memory-bounded undo/redo checkpoints.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

use crate::Document;
use crate::content_ops::{estimated_text_width, visible_page_box};
use crate::document::{
    add_object_checked, box_from_array, inherited_raw, materialize_page, number_object,
    resolved_dict_owned,
};
use crate::form_appearance::number_text;
use crate::model::PageBox;

/// Maximum number of content operators inspected on one page (bounded work
/// on hostile input).
pub const MAX_EDITABLE_PAGE_OPS: usize = 20_000;
/// Maximum number of system fonts recorded in a catalog.
const MAX_CATALOG_FONTS: usize = 512;
/// Default family used by the editing workspace when none is requested.
pub const DEFAULT_FONT_FAMILY: &str = "Helvetica";

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn unsupported(message: impl Into<String>) -> MpdfuError {
    MpdfuError::unsupported(message)
}

// ---------------------------------------------------------------------------
// Public model
// ---------------------------------------------------------------------------

/// Kind of an editable page object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditableKind {
    /// A `BT`..`ET` text block.
    Text,
    /// An image `XObject` drawn with `Do`.
    Image,
    /// A painted vector path.
    Shape,
}

impl EditableKind {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Shape => "shape",
        }
    }
}

/// One selectable object on a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditableObject {
    /// Stable id within this page snapshot (`t0`, `i0`, `s0`, ...).
    pub id: String,
    /// 1-based page number.
    pub page: u32,
    /// Object family.
    pub kind: EditableKind,
    /// Approximate bounding box in unrotated page space (points).
    pub bounds: PageBox,
    /// Decoded plain text for text objects.
    pub text: Option<String>,
    /// Font resource name for text objects, when readable.
    pub font_name: Option<String>,
    /// Font size in points for text objects, when readable.
    pub font_size: Option<f64>,
    /// False when the source object's encoding or operators are not safely editable.
    #[serde(default = "default_editable")]
    pub editable: bool,
    /// Explanation shown when an object is read-only.
    #[serde(default)]
    pub editability_issue: Option<String>,
}

const fn default_editable() -> bool {
    true
}

/// Why a page has no editable text layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NonEditableReason {
    /// The page is a scan/image with no text operators.
    ImageOnly,
    /// Lettering is drawn as glyph outlines (curves/paths), not text.
    OutlinedText,
}

impl NonEditableReason {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImageOnly => "image-only",
            Self::OutlinedText => "outlined-text",
        }
    }
}

/// Editable objects and limits for one page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageEditInfo {
    /// 1-based page number.
    pub page: u32,
    /// Selectable objects in content order.
    pub objects: Vec<EditableObject>,
    /// Set when the page has no editable text layer.
    pub non_editable: Option<NonEditableReason>,
    /// Best-effort notes (unsupported operators, unmappable encodings).
    pub warnings: Vec<String>,
}

/// Requested font family and style for new or restyled text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontRequest {
    /// Family name (a base-14 family or a system TTF/OTF family).
    pub family: String,
    /// Requested style.
    pub style: FontStyle,
}

impl FontRequest {
    /// Build a request for a family in the regular style.
    #[must_use]
    pub fn new(family: impl Into<String>) -> Self {
        Self {
            family: family.into(),
            style: FontStyle::Regular,
        }
    }

    /// Set the style.
    #[must_use]
    pub fn style(mut self, style: FontStyle) -> Self {
        self.style = style;
        self
    }
}

/// Font style selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FontStyle {
    /// Upright, normal weight.
    #[default]
    Regular,
    /// Bold weight.
    Bold,
    /// Italic / oblique.
    Italic,
    /// Bold and italic.
    BoldItalic,
}

impl FontStyle {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::BoldItalic => "bold-italic",
        }
    }
}

/// What was actually used to draw text, including any substitution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontResolution {
    /// Family actually used.
    pub family: String,
    /// Style actually used.
    pub style: FontStyle,
    /// Requested family when the request was substituted.
    pub substituted_from: Option<String>,
    /// Whether the font program was embedded as a TrueType `FontFile2`.
    pub embedded: bool,
    /// True when italic was synthesized from a regular face using a shear.
    #[serde(default)]
    pub synthetic_italic: bool,
}

impl FontResolution {
    /// A stable, human-readable notice for the user, when substituted.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        match (&self.substituted_from, self.synthetic_italic) {
            (Some(requested), true) => Some(
                format!(
                    "Font '{requested}' is unavailable; '{0}' ({1}) was used instead",
                    self.family,
                    self.style.as_str()
                ) + "; italic was synthesized from the regular face",
            ),
            (Some(requested), false) => Some(format!(
                "Font '{requested}' is unavailable; '{0}' ({1}) was used instead",
                self.family,
                self.style.as_str()
            )),
            (None, true) => Some(format!(
                "Font '{}' has no italic face; italic was synthesized from its regular face",
                self.family
            )),
            (None, false) => None,
        }
    }
}

/// One discovered system font file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemFont {
    /// Family guessed from the file stem.
    pub family: String,
    /// Path of the local font file.
    pub path: PathBuf,
}

/// Catalog of locally installed TTF/OTF fonts.
///
/// Discovery reads only OS font directories (plus the current user's font
/// folders) and never downloads anything. A family name is the file stem, so
/// it is a best-effort label; callers show the path as well when precision
/// matters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontCatalog {
    /// Discovered fonts in deterministic path order.
    pub fonts: Vec<SystemFont>,
}

impl FontCatalog {
    /// Scan the usual OS font directories for `.ttf`/`.otf` files.
    #[must_use]
    pub fn discover() -> Self {
        let mut roots: Vec<PathBuf> = Vec::new();
        if cfg!(windows) {
            roots.push(PathBuf::from("C:\\Windows\\Fonts"));
        } else if cfg!(target_os = "macos") {
            roots.push(PathBuf::from("/System/Library/Fonts"));
            roots.push(PathBuf::from("/Library/Fonts"));
        } else {
            roots.push(PathBuf::from("/usr/share/fonts"));
            roots.push(PathBuf::from("/usr/local/share/fonts"));
        }
        for key in ["HOME", "USERPROFILE"] {
            if let Some(home) = std::env::var_os(key) {
                let home = PathBuf::from(home);
                roots.push(home.join(".fonts"));
                roots.push(home.join(".local/share/fonts"));
                roots.push(home.join("Library/Fonts"));
            }
        }
        let mut fonts = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for root in roots {
            collect_fonts(&root, 0, &mut fonts, &mut seen);
            if fonts.len() >= MAX_CATALOG_FONTS {
                break;
            }
        }
        fonts.sort_by(|a, b| a.family.cmp(&b.family).then(a.path.cmp(&b.path)));
        fonts.truncate(MAX_CATALOG_FONTS);
        Self { fonts }
    }

    /// Distinct family names in the catalog.
    #[must_use]
    pub fn families(&self) -> Vec<String> {
        let mut names: Vec<String> = self.fonts.iter().map(|font| font.family.clone()).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Find a family by case-insensitive exact match.
    #[must_use]
    pub fn find(&self, family: &str) -> Option<&SystemFont> {
        let wanted = family.trim().to_ascii_lowercase();
        self.fonts
            .iter()
            .find(|font| font.family.to_ascii_lowercase() == wanted)
    }

    fn find_style(&self, family: &str, style: FontStyle) -> Option<(&SystemFont, bool)> {
        let wanted = font_face(family);
        let candidates: Vec<_> = self
            .fonts
            .iter()
            .filter_map(|font| {
                let (mut base, mut bold, mut italic) = font_face(&font.family);
                if base != wanted.0 {
                    let normalized: String = font
                        .family
                        .chars()
                        .filter(char::is_ascii_alphanumeric)
                        .flat_map(char::to_lowercase)
                        .collect();
                    if normalized.strip_suffix('i') == Some(wanted.0.as_str()) {
                        base.clone_from(&wanted.0);
                        italic = true;
                        bold = false;
                    }
                }
                (base == wanted.0).then_some((font, bold, italic))
            })
            .collect();
        let requested = match style {
            FontStyle::Regular => (false, false),
            FontStyle::Bold => (true, false),
            FontStyle::Italic => (false, true),
            FontStyle::BoldItalic => (true, true),
        };
        if let Some((font, _, _)) = candidates
            .iter()
            .find(|(_, bold, italic)| (*bold, *italic) == requested)
        {
            return Some((font, false));
        }
        // Italic may be synthesized with a documented shear when the family
        // has no italic face. Bold is never claimed for a regular face.
        if requested.1
            && !requested.0
            && let Some((font, false, false)) =
                candidates.iter().find(|(_, bold, italic)| !bold && !italic)
        {
            return Some((font, true));
        }
        None
    }
}

fn font_face(name: &str) -> (String, bool, bool) {
    let normalized: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect();
    for (suffix, bold, italic) in [
        ("bolditalicmt", true, true),
        ("boldobliquemt", true, true),
        ("boldmt", true, false),
        ("italicmt", false, true),
        ("obliquemt", false, true),
        ("regularmt", false, false),
        ("bolditalic", true, true),
        ("boldoblique", true, true),
        ("demibolditalic", true, true),
        ("semibolditalic", true, true),
        ("bold", true, false),
        ("demibold", true, false),
        ("semibold", true, false),
        ("black", true, false),
        ("italic", false, true),
        ("oblique", false, true),
        ("regular", false, false),
        ("normal", false, false),
        ("book", false, false),
        ("mt", false, false),
        ("bd", true, false),
        ("bi", true, true),
        ("it", false, true),
    ] {
        if let Some(base) = normalized.strip_suffix(suffix)
            && !base.is_empty()
        {
            return (base.to_owned(), bold, italic);
        }
    }
    (normalized, false, false)
}

/// File format of an extracted embedded image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageFormat {
    /// JPEG bytes preserved verbatim (`DCTDecode`).
    Jpeg,
    /// PNG bytes produced from a decoded Flate stream.
    Png,
    /// JPEG 2000 bytes preserved verbatim (`JPXDecode`).
    Jpx,
}

impl ImageFormat {
    /// Stable file extension.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Jpx => "jp2",
        }
    }
}

/// An embedded image recovered from a page resource dictionary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedImage {
    /// 1-based page carrying the image.
    pub page: u32,
    /// Resource name in the page's `/XObject` dictionary.
    pub resource_name: String,
    /// Image width in pixels.
    pub width_px: u32,
    /// Image height in pixels.
    pub height_px: u32,
    /// File format of `bytes`.
    pub format: ImageFormat,
    /// Bytes to write to disk (original where the format allows).
    pub bytes: Vec<u8>,
}

/// Page-box or rotation field changed by an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GeometryKey {
    /// The page media box.
    MediaBox,
    /// The page crop box.
    CropBox,
    /// The page rotation in degrees.
    Rotate,
}

/// Value of a page geometry field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GeometryValue {
    /// A box; `None` removes the entry so it falls back to its inherited value.
    Box(Option<PageBox>),
    /// Rotation in degrees.
    Rotation(i32),
}

/// One reversible geometry change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeometryChange {
    /// 1-based page.
    pub page: u32,
    /// Field that changed.
    pub key: GeometryKey,
    /// Value before the edit.
    pub before: GeometryValue,
    /// Value after the edit.
    pub after: GeometryValue,
}

/// Requested page geometry. A `None` field is left untouched.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PageGeometry {
    /// New media box.
    pub media_box: Option<PageBox>,
    /// New crop box.
    pub crop_box: Option<PageBox>,
    /// Absolute rotation, normalised into `0..360`.
    pub rotation: Option<i32>,
}

impl PageGeometry {
    /// Set only the media box.
    #[must_use]
    pub fn media(box_value: PageBox) -> Self {
        Self {
            media_box: Some(box_value),
            ..Self::default()
        }
    }

    /// Set only the crop box.
    #[must_use]
    pub fn crop(box_value: PageBox) -> Self {
        Self {
            crop_box: Some(box_value),
            ..Self::default()
        }
    }

    /// Set only the rotation.
    #[must_use]
    pub fn rotation(degrees: i32) -> Self {
        Self {
            rotation: Some(degrees),
            ..Self::default()
        }
    }
}

/// Before/after bytes of one page's content stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageSnapshot {
    /// 1-based page.
    pub page: u32,
    /// Exact content bytes before the edit.
    pub before: Vec<u8>,
    /// Exact content bytes after the edit.
    pub after: Vec<u8>,
}

/// A reversible editing transaction returned by every mutation in this module.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EditTransaction {
    /// Content-stream snapshots, one per changed page.
    pub pages: Vec<PageSnapshot>,
    /// Structural geometry changes.
    pub geometry: Vec<GeometryChange>,
    /// Fonts actually used, including substitution notices.
    pub fonts: Vec<FontResolution>,
    /// Loss or limitation notes to show the user.
    pub warnings: Vec<String>,
}

impl EditTransaction {
    /// Whether this transaction changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty() && self.geometry.is_empty()
    }

    /// All unique font-substitution notices from this transaction.
    #[must_use]
    pub fn substitution_notices(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .fonts
            .iter()
            .filter_map(FontResolution::notice)
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

// ---------------------------------------------------------------------------
// Affine helpers (PDF matrices, row-vector convention)
// ---------------------------------------------------------------------------

type Matrix = [f64; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn mul(a: Matrix, b: Matrix) -> Matrix {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

#[allow(
    clippy::cast_precision_loss,
    reason = "page geometry values are small, finite points"
)]
fn inverse(matrix: Matrix) -> Option<Matrix> {
    let determinant = matrix[0] * matrix[3] - matrix[1] * matrix[2];
    if !determinant.is_finite() || determinant.abs() < 1.0e-9 {
        return None;
    }
    let mut out = [0.0_f64; 6];
    out[0] = matrix[3] / determinant;
    out[1] = -matrix[1] / determinant;
    out[2] = -matrix[2] / determinant;
    out[3] = matrix[0] / determinant;
    out[4] = -(matrix[0] * matrix[4] + matrix[2] * matrix[5]) / determinant;
    out[5] = -(matrix[1] * matrix[4] + matrix[3] * matrix[5]) / determinant;
    Some(out)
}

fn transform(matrix: Matrix, x: f64, y: f64) -> (f64, f64) {
    (
        matrix[0] * x + matrix[2] * y + matrix[4],
        matrix[1] * x + matrix[3] * y + matrix[5],
    )
}

fn translate(dx: f64, dy: f64) -> Matrix {
    [1.0, 0.0, 0.0, 1.0, dx, dy]
}

fn scale_about(sx: f64, sy: f64, cx: f64, cy: f64) -> Matrix {
    [sx, 0.0, 0.0, sy, cx - sx * cx, cy - sy * cy]
}

/// Convert a page-space transform into the local transform to splice at an
/// object whose enclosing CTM is `base`.
fn local_transform(base: Matrix, page_transform: Matrix) -> Matrix {
    match inverse(base) {
        Some(inv) => mul(inv, mul(page_transform, base)),
        None => page_transform,
    }
}

fn normalize_rotation(degrees: i32) -> i32 {
    degrees.rem_euclid(360)
}

fn finite_box(value: PageBox, what: &str) -> Result<PageBox> {
    let values = [value.x1, value.y1, value.x2, value.y2];
    if values.iter().any(|v| !v.is_finite())
        || value.width() <= 0.0
        || value.height() <= 0.0
        || value.width() > 14_400.0
        || value.height() > 14_400.0
    {
        return Err(usage(format!(
            "{what} needs finite coordinates and positive sides of at most 14400 points"
        )));
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// Content stream tokenizer with byte spans
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number {
        start: usize,
        end: usize,
        value: f64,
    },
    Str {
        start: usize,
        end: usize,
        bytes: Vec<u8>,
        hex: bool,
    },
    Name {
        start: usize,
        end: usize,
        value: String,
    },
    ArrayOpen {
        start: usize,
        end: usize,
    },
    ArrayClose {
        start: usize,
        end: usize,
    },
    DictOpen {
        start: usize,
        end: usize,
    },
    DictClose {
        start: usize,
        end: usize,
    },
    Op {
        start: usize,
        end: usize,
        name: String,
    },
    Other {
        start: usize,
        end: usize,
    },
}

impl Token {
    const fn span(&self) -> (usize, usize) {
        match self {
            Self::Number { start, end, .. }
            | Self::Str { start, end, .. }
            | Self::Name { start, end, .. }
            | Self::ArrayOpen { start, end }
            | Self::ArrayClose { start, end }
            | Self::DictOpen { start, end }
            | Self::DictClose { start, end }
            | Self::Op { start, end, .. }
            | Self::Other { start, end } => (*start, *end),
        }
    }
}

fn is_white(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn is_delim(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[allow(clippy::too_many_lines, reason = "one branch per PDF token class")]
fn tokenize(content: &[u8]) -> Vec<Token> {
    let mut out = Vec::new();
    let mut index = 0_usize;
    while index < content.len() {
        let start = index;
        let byte = content[index];
        if is_white(byte) {
            index += 1;
            continue;
        }
        if byte == b'%' {
            while index < content.len() && content[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        match byte {
            b'(' => {
                let (bytes, next) = read_literal(content, index);
                out.push(Token::Str {
                    start,
                    end: next,
                    bytes,
                    hex: false,
                });
                index = next;
            }
            b'<' if content.get(index + 1) == Some(&b'<') => {
                index += 2;
                out.push(Token::DictOpen { start, end: index });
            }
            b'<' => {
                let (bytes, next) = read_hex(content, index);
                out.push(Token::Str {
                    start,
                    end: next,
                    bytes,
                    hex: true,
                });
                index = next;
            }
            b'>' if content.get(index + 1) == Some(&b'>') => {
                index += 2;
                out.push(Token::DictClose { start, end: index });
            }
            b'[' => {
                index += 1;
                out.push(Token::ArrayOpen { start, end: index });
            }
            b']' => {
                index += 1;
                out.push(Token::ArrayClose { start, end: index });
            }
            b'/' => {
                index += 1;
                while index < content.len()
                    && !is_white(content[index])
                    && !is_delim(content[index])
                {
                    index += 1;
                }
                let value = crate::document::decode_pdf_name(&content[start + 1..index]);
                out.push(Token::Name {
                    start,
                    end: index,
                    value,
                });
            }
            b')' | b'{' | b'}' | b'>' => {
                index += 1;
                out.push(Token::Other { start, end: index });
            }
            _ => {
                while index < content.len()
                    && !is_white(content[index])
                    && !is_delim(content[index])
                {
                    index += 1;
                }
                if index == start {
                    index += 1;
                    continue;
                }
                let Ok(word) = std::str::from_utf8(&content[start..index]) else {
                    out.push(Token::Other { start, end: index });
                    continue;
                };
                if word == "BI" {
                    // Inline images carry arbitrary binary data: skip to EI.
                    index = skip_inline_image(content, index);
                    out.push(Token::Other { start, end: index });
                    continue;
                }
                if let Ok(value) = word.parse::<f64>() {
                    out.push(Token::Number {
                        start,
                        end: index,
                        value,
                    });
                } else {
                    out.push(Token::Op {
                        start,
                        end: index,
                        name: word.to_owned(),
                    });
                }
            }
        }
    }
    out
}

fn skip_inline_image(content: &[u8], start: usize) -> usize {
    let mut index = start;
    while index + 2 < content.len() {
        if content[index] == b'E' && content[index + 1] == b'I' && is_white(content[index + 2]) {
            return index + 2;
        }
        index += 1;
    }
    content.len()
}

fn read_literal(content: &[u8], start: usize) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut depth = 1_usize;
    let mut index = start + 1;
    while index < content.len() {
        let byte = content[index];
        match byte {
            b'\\' => {
                index += 1;
                let Some(escaped) = content.get(index).copied() else {
                    break;
                };
                match escaped {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'0'..=b'7' => {
                        let mut value = u32::from(escaped - b'0');
                        for _ in 0..2 {
                            match content.get(index + 1).copied() {
                                Some(next @ b'0'..=b'7') => {
                                    value = value * 8 + u32::from(next - b'0');
                                    index += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push(u8::try_from(value % 256).unwrap_or(0));
                    }
                    b'\n' => {}
                    b'\r' => {
                        if content.get(index + 1) == Some(&b'\n') {
                            index += 1;
                        }
                    }
                    other => out.push(other),
                }
                index += 1;
            }
            b'(' => {
                depth += 1;
                out.push(byte);
                index += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return (out, index + 1);
                }
                out.push(byte);
                index += 1;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    (out, index)
}

fn read_hex(content: &[u8], start: usize) -> (Vec<u8>, usize) {
    let mut digits = Vec::new();
    let mut index = start + 1;
    while index < content.len() && content[index] != b'>' {
        if content[index].is_ascii_hexdigit() {
            digits.push(content[index]);
        }
        index += 1;
    }
    if digits.len() % 2 == 1 {
        digits.push(b'0');
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    for pair in digits.chunks(2) {
        if let Ok(text) = std::str::from_utf8(pair) {
            if let Ok(value) = u8::from_str_radix(text, 16) {
                out.push(value);
            }
        }
    }
    (out, (index + 1).min(content.len()))
}

/// Decode `WinAnsi` bytes to a readable string (best effort).
fn decode_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        out.push(char::from_u32(u32::from(win_ansi_unicode(*byte))).unwrap_or('\u{fffd}'));
    }
    out
}

/// Escape bytes for a PDF literal string.
fn escape_literal(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        match byte {
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(char::from(*byte)),
            other => {
                let _ = write!(out, "\\{other:03o}");
            }
        }
    }
    out
}

/// WinAnsi-encode a string, replacing unrepresentable characters with `?`.
#[allow(
    clippy::cast_possible_truncation,
    reason = "WinAnsi codes are checked to be <= 0xFF"
)]
fn win_ansi(text: &str) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(text.len());
    let mut replaced = 0_usize;
    for ch in text.chars() {
        let code = match ch {
            '\u{20}'..='\u{7e}' | '\u{a0}'..='\u{ff}' => Some(u32::from(ch)),
            '\u{20ac}' => Some(0x80),
            '\u{201a}' => Some(0x82),
            '\u{0192}' => Some(0x83),
            '\u{201e}' => Some(0x84),
            '\u{2026}' => Some(0x85),
            '\u{2020}' => Some(0x86),
            '\u{2021}' => Some(0x87),
            '\u{02c6}' => Some(0x88),
            '\u{2030}' => Some(0x89),
            '\u{0160}' => Some(0x8a),
            '\u{2039}' => Some(0x8b),
            '\u{0152}' => Some(0x8c),
            '\u{017d}' => Some(0x8e),
            '\u{2018}' => Some(0x91),
            '\u{2019}' => Some(0x92),
            '\u{201c}' => Some(0x93),
            '\u{201d}' => Some(0x94),
            '\u{2022}' => Some(0x95),
            '\u{2013}' => Some(0x96),
            '\u{2014}' => Some(0x97),
            '\u{02dc}' => Some(0x98),
            '\u{2122}' => Some(0x99),
            '\u{0161}' => Some(0x9a),
            '\u{203a}' => Some(0x9b),
            '\u{0153}' => Some(0x9c),
            '\u{017e}' => Some(0x9e),
            '\u{0178}' => Some(0x9f),
            _ => None,
        };
        if let Some(byte) = code.and_then(|value| u8::try_from(value).ok()) {
            out.push(byte);
        } else {
            out.push(b'?');
            replaced += 1;
        }
    }
    (out, replaced)
}

// ---------------------------------------------------------------------------
// Object discovery
// ---------------------------------------------------------------------------

struct TextBlock {
    start: usize,
    strings: Vec<(usize, usize, Vec<u8>)>,
    tf: Vec<((usize, usize), (usize, usize))>,
    size: f64,
    font: Option<String>,
    editable: bool,
    editability_issue: Option<String>,
    winansi: bool,
    anchor: Option<Matrix>,
    seen_strings: HashSet<usize>,
}

struct PathGroup {
    start: usize,
    points: Vec<(f64, f64)>,
    curve_count: usize,
}

#[derive(Clone)]
enum Extra {
    Text {
        strings: Vec<(usize, usize, Vec<u8>)>,
        tf: Vec<((usize, usize), (usize, usize))>,
    },
    Image,
    Shape,
}

#[derive(Clone)]
struct Found {
    span: (usize, usize),
    base: Matrix,
    bounds: PageBox,
    kind: EditableKind,
    text: Option<String>,
    font_name: Option<String>,
    font_size: Option<f64>,
    editable: bool,
    editability_issue: Option<String>,
    winansi: bool,
    extra: Extra,
}

#[derive(Clone)]
struct FontDescriptor {
    base_name: String,
    editable: bool,
    winansi: bool,
    issue: Option<String>,
}

fn numbers(tokens: &[Token], operands: &[usize]) -> Vec<f64> {
    operands
        .iter()
        .filter_map(|index| match tokens.get(*index) {
            Some(Token::Number { value, .. }) => Some(*value),
            _ => None,
        })
        .collect()
}

fn start_of_last_numbers(tokens: &[Token], operands: &[usize], count: usize) -> Option<usize> {
    let starts: Vec<usize> = operands
        .iter()
        .rev()
        .filter_map(|index| match tokens.get(*index) {
            Some(Token::Number { start, .. }) => Some(*start),
            _ => None,
        })
        .take(count)
        .collect();
    (starts.len() == count).then(|| *starts.iter().min().unwrap_or(&0))
}

fn names(tokens: &[Token], operands: &[usize]) -> Vec<String> {
    operands
        .iter()
        .filter_map(|index| match tokens.get(*index) {
            Some(Token::Name { value, .. }) => Some(value.clone()),
            _ => None,
        })
        .collect()
}

fn points_box(points: &[(f64, f64)]) -> Option<PageBox> {
    let first = points.first()?;
    let mut box_value = PageBox {
        x1: first.0,
        y1: first.1,
        x2: first.0,
        y2: first.1,
    };
    for point in points.iter().skip(1) {
        box_value.x1 = box_value.x1.min(point.0);
        box_value.y1 = box_value.y1.min(point.1);
        box_value.x2 = box_value.x2.max(point.0);
        box_value.y2 = box_value.y2.max(point.1);
    }
    if box_value.width() <= 0.0 || box_value.height() <= 0.0 {
        // Give zero-area paths a minimal extent so they remain selectable.
        box_value.x2 += 1.0;
        box_value.y2 += 1.0;
    }
    Some(box_value)
}

fn font_base_names(
    doc: &lopdf::Document,
    page_id: ObjectId,
) -> std::collections::HashMap<String, FontDescriptor> {
    let Some(resources) = inherited_raw(doc, page_id, b"Resources") else {
        return std::collections::HashMap::new();
    };
    let Some(dict) = resolved_dict_owned(doc, &resources) else {
        return std::collections::HashMap::new();
    };
    let Some(fonts) = dict
        .get(b"Font")
        .ok()
        .and_then(|value| resolved_dict_owned(doc, value))
    else {
        return std::collections::HashMap::new();
    };
    let mut out = std::collections::HashMap::new();
    for (name, value) in &fonts {
        if let Some(dictionary) = resolved_dict_owned(doc, value) {
            if let Some(base) = crate::document::dict_name(doc, &dictionary, b"BaseFont") {
                let subtype = crate::document::dict_name(doc, &dictionary, b"Subtype");
                let encoding_object = dictionary
                    .get(b"Encoding")
                    .ok()
                    .and_then(|value| crate::document::resolve(doc, value));
                let encoding = encoding_object
                    .and_then(|value| value.as_name().ok())
                    .map(crate::document::decode_pdf_name);
                let encoding_is_dictionary =
                    encoding_object.is_some_and(|value| value.as_dict().is_ok());
                let encoding_is_unknown =
                    dictionary.has(b"Encoding") && encoding.is_none() && !encoding_is_dictionary;
                let issue = if subtype.as_deref() == Some("Type0") {
                    Some(
                        "Type 0/CID fonts use encoded character codes and are read-only".to_owned(),
                    )
                } else if encoding_is_dictionary
                    || encoding_is_unknown
                    || encoding
                        .as_deref()
                        .is_some_and(|name| name != "WinAnsiEncoding")
                {
                    Some("custom or non-WinAnsi font encoding is read-only".to_owned())
                } else if subtype
                    .as_deref()
                    .is_none_or(|name| !matches!(name, "Type1" | "TrueType" | "MMType1"))
                {
                    Some("font type is not supported for safe text editing".to_owned())
                } else {
                    None
                };
                out.insert(
                    crate::document::decode_pdf_name(name),
                    FontDescriptor {
                        base_name: base,
                        editable: issue.is_none(),
                        winansi: encoding.as_deref() == Some("WinAnsiEncoding"),
                        issue,
                    },
                );
            }
        }
    }
    out
}

fn image_names(doc: &lopdf::Document, page_id: ObjectId) -> HashSet<String> {
    let Some(resources) = inherited_raw(doc, page_id, b"Resources") else {
        return HashSet::new();
    };
    let Some(dict) = resolved_dict_owned(doc, &resources) else {
        return HashSet::new();
    };
    let Some(xobjects) = dict
        .get(b"XObject")
        .ok()
        .and_then(|value| resolved_dict_owned(doc, value))
    else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for (name, value) in &xobjects {
        if let Some(stream) = crate::document::resolve(doc, value) {
            if let Some(dictionary) = crate::document::dict_of_object(stream) {
                if crate::document::dict_name(doc, dictionary, b"Subtype").as_deref()
                    == Some("Image")
                {
                    out.insert(crate::document::decode_pdf_name(name));
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_lines, reason = "single pass over content operators")]
fn find_objects(
    doc: &lopdf::Document,
    page: u32,
    page_id: ObjectId,
    content: &[u8],
) -> (Vec<Found>, Vec<String>, bool, bool) {
    let tokens = tokenize(content);
    let image_xobjects = image_names(doc, page_id);
    let font_bases = font_base_names(doc, page_id);
    let mut found: Vec<Found> = Vec::new();
    let mut warnings = Vec::new();
    let mut op_count = 0_usize;
    let mut operands: Vec<usize> = Vec::new();
    let mut ctm = IDENTITY;
    let mut states: Vec<(Matrix, Option<(usize, Matrix)>)> = Vec::new();
    let mut last_cm: Option<(usize, Matrix)> = None;
    let mut text: Option<TextBlock> = None;
    let mut path: Option<PathGroup> = None;
    let mut text_ops = 0_usize;
    let mut path_ops = 0_usize;
    let mut small_curved_paths = 0_usize;

    for (index, token) in tokens.iter().enumerate() {
        let Token::Op { name, .. } = token else {
            operands.push(index);
            continue;
        };
        op_count += 1;
        if op_count > MAX_EDITABLE_PAGE_OPS {
            warnings.push(format!(
                "only the first {MAX_EDITABLE_PAGE_OPS} operators were inspected on page {page}"
            ));
            break;
        }
        match name.as_str() {
            "q" => {
                states.push((ctm, last_cm));
                last_cm = None;
            }
            "Q" => {
                if let Some((previous, previous_cm)) = states.pop() {
                    ctm = previous;
                    last_cm = previous_cm;
                }
            }
            "cm" => {
                let values = numbers(&tokens, &operands);
                if values.len() >= 6 {
                    let matrix: Matrix = [
                        values[values.len() - 6],
                        values[values.len() - 5],
                        values[values.len() - 4],
                        values[values.len() - 3],
                        values[values.len() - 2],
                        values[values.len() - 1],
                    ];
                    let (operator_start, _) = token.span();
                    let start =
                        start_of_last_numbers(&tokens, &operands, 6).unwrap_or(operator_start);
                    last_cm = Some((start, ctm));
                    ctm = mul(matrix, ctm);
                }
            }
            "BT" => {
                text = Some(TextBlock {
                    start: token.span().0,
                    strings: Vec::new(),
                    tf: Vec::new(),
                    size: 12.0,
                    font: None,
                    editable: true,
                    editability_issue: None,
                    winansi: false,
                    anchor: None,
                    seen_strings: HashSet::new(),
                });
            }
            "ET" => {
                if let Some(block) = text.take() {
                    let end = token.span().1;
                    if !block.strings.is_empty() {
                        let mut text_value = String::new();
                        for (_, _, bytes) in &block.strings {
                            text_value.push_str(&decode_text(bytes));
                        }
                        let (x, y) = block
                            .anchor
                            .map_or((0.0, 0.0), |matrix| transform(matrix, 0.0, 0.0));
                        let width = estimated_text_width(
                            &text_value,
                            block.size,
                            crate::StandardFont::Helvetica,
                        );
                        let bounds = PageBox {
                            x1: x,
                            y1: y - block.size * 0.2,
                            x2: x + width.max(block.size * 0.2),
                            y2: y + block.size * 0.8,
                        };
                        found.push(Found {
                            span: (block.start, end),
                            base: ctm,
                            bounds,
                            kind: EditableKind::Text,
                            text: block.editable.then_some(text_value),
                            font_name: block.font.clone(),
                            font_size: Some(block.size),
                            editable: block.editable,
                            editability_issue: block.editability_issue,
                            winansi: block.winansi,
                            extra: Extra::Text {
                                strings: block.strings,
                                tf: block.tf,
                            },
                        });
                    }
                }
            }
            "Tf" => {
                let values = numbers(&tokens, &operands);
                let font_names = names(&tokens, &operands);
                if let Some(block) = text.as_mut() {
                    let name_span = operands
                        .iter()
                        .find(|index| matches!(tokens.get(**index), Some(Token::Name { .. })))
                        .map_or((0, 0), |index| tokens[*index].span());
                    let size_span = operands
                        .iter()
                        .find(|index| matches!(tokens.get(**index), Some(Token::Number { .. })))
                        .map_or((0, 0), |index| tokens[*index].span());
                    block.tf.push((name_span, size_span));
                    if let Some(size) = values.last() {
                        if size.is_finite() && *size > 0.0 {
                            block.size = *size;
                        }
                    }
                    if let Some(name) = font_names.last() {
                        if let Some(descriptor) = font_bases.get(name) {
                            block.font = Some(descriptor.base_name.clone());
                            block.winansi = descriptor.winansi;
                            if !descriptor.editable {
                                block.editable = false;
                                block.editability_issue.clone_from(&descriptor.issue);
                                if let Some(issue) = &descriptor.issue {
                                    warnings
                                        .push(format!("text using /{name} is read-only: {issue}"));
                                }
                            }
                        } else {
                            block.font = Some(name.clone());
                            block.editable = false;
                            block.editability_issue =
                                Some("font resource could not be resolved safely".to_owned());
                            warnings.push(format!(
                                "text using /{name} is read-only: font resource could not be resolved safely"
                            ));
                        }
                    }
                }
            }
            "Tm" => {
                let values = numbers(&tokens, &operands);
                if values.len() >= 6 {
                    let matrix: Matrix = [
                        values[values.len() - 6],
                        values[values.len() - 5],
                        values[values.len() - 4],
                        values[values.len() - 3],
                        values[values.len() - 2],
                        values[values.len() - 1],
                    ];
                    if let Some(block) = text.as_mut() {
                        // Text renders through the text matrix and then the CTM.
                        block.anchor = Some(mul(ctm, matrix));
                    }
                }
            }
            "Td" | "TD" => {
                let values = numbers(&tokens, &operands);
                if values.len() >= 2 {
                    let dx = values[values.len() - 2];
                    let dy = values[values.len() - 1];
                    if let Some(block) = text.as_mut() {
                        let previous = block.anchor.unwrap_or(ctm);
                        block.anchor = Some(mul(translate(dx, dy), previous));
                    }
                }
            }
            "Tj" | "TJ" | "'" | "\"" => {
                text_ops += 1;
                if let Some(block) = text.as_mut() {
                    if block.anchor.is_none() {
                        block.anchor = Some(ctm);
                    }
                    for operand in &operands {
                        if let Some(Token::Str {
                            start, end, bytes, ..
                        }) = tokens.get(*operand)
                        {
                            if !block.winansi
                                && bytes.iter().any(|byte| *byte >= 0x80)
                                && block.editable
                            {
                                block.editable = false;
                                block.editability_issue = Some(
                                    "text bytes require a non-WinAnsi font encoding or Unicode mapping"
                                        .to_owned(),
                                );
                                warnings.push(
                                    "text using the font's default encoding contains non-ASCII bytes and is read-only without a Unicode mapping"
                                        .to_owned(),
                                );
                            }
                            if block.winansi
                                && bytes.iter().any(|byte| !winansi_defined(*byte))
                                && block.editable
                            {
                                block.editable = false;
                                block.editability_issue = Some(
                                    "text contains undefined WinAnsi codes without a Unicode mapping"
                                        .to_owned(),
                                );
                                warnings.push(
                                    "text contains undefined WinAnsi codes and is read-only without a Unicode mapping"
                                        .to_owned(),
                                );
                            }
                            if block.seen_strings.insert(*start) {
                                block.strings.push((*start, *end, bytes.clone()));
                            }
                        }
                    }
                }
            }
            "re" => {
                path_ops += 1;
                let values = numbers(&tokens, &operands);
                if values.len() >= 4 {
                    let x = values[values.len() - 4];
                    let y = values[values.len() - 3];
                    let width = values[values.len() - 2];
                    let height = values[values.len() - 1];
                    let corners = [
                        (x, y),
                        (x + width, y),
                        (x, y + height),
                        (x + width, y + height),
                    ];
                    let group = path.get_or_insert(PathGroup {
                        start: start_of_last_numbers(&tokens, &operands, 4)
                            .unwrap_or(token.span().0),
                        points: Vec::new(),
                        curve_count: 0,
                    });
                    for point in corners {
                        group.points.push(transform(ctm, point.0, point.1));
                    }
                }
            }
            "m" | "l" => {
                path_ops += 1;
                let values = numbers(&tokens, &operands);
                if values.len() >= 2 {
                    let (x, y) = transform(ctm, values[values.len() - 2], values[values.len() - 1]);
                    path.get_or_insert(PathGroup {
                        start: start_of_last_numbers(&tokens, &operands, 2)
                            .unwrap_or(token.span().0),
                        points: Vec::new(),
                        curve_count: 0,
                    })
                    .points
                    .push((x, y));
                }
            }
            "c" => {
                path_ops += 1;
                let values = numbers(&tokens, &operands);
                if values.len() >= 6 {
                    let (x, y) = transform(ctm, values[values.len() - 2], values[values.len() - 1]);
                    let group = path.get_or_insert(PathGroup {
                        start: start_of_last_numbers(&tokens, &operands, 6)
                            .unwrap_or(token.span().0),
                        points: Vec::new(),
                        curve_count: 0,
                    });
                    group.points.push((x, y));
                    group.curve_count += 1;
                }
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                if let Some(group) = path.take() {
                    if let Some(bounds) = points_box(&group.points) {
                        if group.curve_count > 0
                            && bounds.width() <= 120.0
                            && bounds.height() <= 120.0
                        {
                            small_curved_paths += 1;
                        }
                        found.push(Found {
                            span: (group.start, token.span().1),
                            base: ctm,
                            bounds,
                            kind: EditableKind::Shape,
                            text: None,
                            font_name: None,
                            font_size: None,
                            editable: true,
                            editability_issue: None,
                            winansi: false,
                            extra: Extra::Shape,
                        });
                    }
                }
            }
            "n" => {
                path = None;
            }
            "Do" => {
                let names = names(&tokens, &operands);
                if let Some(name) = names.last() {
                    if image_xobjects.contains(name) {
                        let (cm_start, base) = last_cm.unwrap_or((token.span().0, ctm));
                        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
                        let points: Vec<(f64, f64)> = corners
                            .iter()
                            .map(|point| transform(ctm, point.0, point.1))
                            .collect();
                        if let Some(bounds) = points_box(&points) {
                            found.push(Found {
                                span: (cm_start, token.span().1),
                                base,
                                bounds,
                                kind: EditableKind::Image,
                                text: None,
                                font_name: None,
                                font_size: None,
                                editable: true,
                                editability_issue: None,
                                winansi: false,
                                extra: Extra::Image,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        operands.clear();
    }
    if text_ops == 0 {
        warnings.push("no editable text operators were found on this page".to_owned());
    }
    (
        found,
        warnings,
        text_ops == 0,
        small_curved_paths >= 8 && path_ops >= 24,
    )
}

// ---------------------------------------------------------------------------
// Page content access
// ---------------------------------------------------------------------------

fn page_id(doc: &Document, page: u32) -> Result<ObjectId> {
    doc.inner
        .get_pages()
        .get(&page)
        .copied()
        .ok_or_else(|| usage(format!("page {page} is out of range")))
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "uniform fallible interface for callers that also resolve page objects"
)]
fn page_content(doc: &Document, page_id: ObjectId) -> Result<Vec<u8>> {
    // Read the content streams directly instead of using
    // `lopdf::Document::get_page_content`, which appends a newline to every
    // stream it concatenates. Reading here keeps byte spans and undo
    // snapshots idempotent across save/reopen cycles.
    let contents = doc
        .inner
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Contents").ok().cloned());
    let resolve_stream = |object: &Object| -> Option<Vec<u8>> {
        let resolved = crate::document::resolve(&doc.inner, object)?;
        match resolved {
            Object::Stream(stream) => Some(
                stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone()),
            ),
            _ => None,
        }
    };
    let pieces: Vec<Vec<u8>> = match contents {
        Some(Object::Reference(id)) => match doc.inner.get_object(id).ok().cloned() {
            Some(Object::Array(items)) => items.iter().filter_map(resolve_stream).collect(),
            Some(other) => resolve_stream(&other).into_iter().collect(),
            None => Vec::new(),
        },
        Some(Object::Array(items)) => items.iter().filter_map(resolve_stream).collect(),
        Some(other) => resolve_stream(&other).into_iter().collect(),
        None => Vec::new(),
    };
    let mut out = Vec::new();
    for (index, piece) in pieces.into_iter().enumerate() {
        if index > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(&piece);
    }
    Ok(out)
}

fn set_page_content(doc: &mut Document, page_id: ObjectId, bytes: &[u8]) -> Result<()> {
    let existing = doc
        .inner
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Contents").ok().cloned());
    let write_stream =
        |doc: &mut Document, id: ObjectId, bytes: &[u8], first: bool| -> Result<()> {
            let object = doc.inner.get_object(id).ok().cloned();
            match object {
                Some(Object::Stream(mut stream)) => {
                    stream.content = if first { bytes.to_vec() } else { Vec::new() };
                    stream.dict.remove(b"Filter");
                    stream.dict.remove(b"DecodeParms");
                    stream.dict.set(
                        b"Length",
                        Object::Integer(i64::try_from(stream.content.len()).unwrap_or(i64::MAX)),
                    );
                    if let Ok(slot) = doc.inner.get_object_mut(id) {
                        *slot = Object::Stream(stream);
                    }
                    Ok(())
                }
                _ => Err(unsupported("a page content object is not a stream")),
            }
        };
    match existing {
        Some(Object::Reference(id)) => {
            let resolved = doc.inner.get_object(id).ok().cloned();
            match resolved {
                Some(Object::Array(items)) if !items.is_empty() => {
                    for (position, item) in items.iter().enumerate() {
                        if let Object::Reference(child) = item {
                            write_stream(doc, *child, bytes, position == 0)?;
                        }
                    }
                }
                _ => write_stream(doc, id, bytes, true)?,
            }
        }
        Some(Object::Array(items)) => {
            let mut refs = Vec::new();
            for item in items {
                match item {
                    Object::Reference(id) => refs.push(id),
                    Object::Stream(stream) => {
                        refs.push(add_object_checked(&mut doc.inner, Object::Stream(stream))?);
                    }
                    _ => {}
                }
            }
            if refs.is_empty() {
                let id = add_object_checked(
                    &mut doc.inner,
                    Object::Stream(Stream::new(Dictionary::new(), bytes.to_vec())),
                )?;
                refs.push(id);
            }
            for (position, id) in refs.iter().enumerate() {
                write_stream(doc, *id, bytes, position == 0)?;
            }
            if let Ok(page) = doc.inner.get_dictionary_mut(page_id) {
                let array: Vec<Object> = refs.into_iter().map(Object::Reference).collect();
                if array.len() == 1 {
                    page.set(b"Contents", array[0].clone());
                } else {
                    page.set(b"Contents", Object::Array(array));
                }
            }
        }
        Some(Object::Stream(mut stream)) => {
            stream.content = bytes.to_vec();
            stream.dict.remove(b"Filter");
            stream.dict.remove(b"DecodeParms");
            stream.dict.set(
                b"Length",
                Object::Integer(i64::try_from(stream.content.len()).unwrap_or(i64::MAX)),
            );
            if let Ok(page) = doc.inner.get_dictionary_mut(page_id) {
                page.set(b"Contents", Object::Stream(stream));
            }
        }
        _ => {
            let id = add_object_checked(
                &mut doc.inner,
                Object::Stream(Stream::new(Dictionary::new(), bytes.to_vec())),
            )?;
            if let Ok(page) = doc.inner.get_dictionary_mut(page_id) {
                page.set(b"Contents", Object::Reference(id));
            }
        }
    }
    doc.touch();
    Ok(())
}

fn splice_bytes(original: &[u8], edits: &[(usize, usize, Vec<u8>)]) -> Vec<u8> {
    let mut ordered: Vec<&(usize, usize, Vec<u8>)> = edits.iter().collect();
    ordered.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = original.to_vec();
    for (start, end, replacement) in ordered {
        let from = (*start).min(out.len());
        let to = (*end).min(out.len()).max(from);
        out.splice(from..to, replacement.iter().copied());
    }
    out
}

fn transformed_span(content: &[u8], span: (usize, usize), matrix: Matrix) -> Result<Vec<u8>> {
    // PDF content streams are arbitrary bytes; in particular, WinAnsi text
    // strings are not necessarily valid UTF-8. Keep the original span raw.
    let original = content
        .get(span.0..span.1)
        .ok_or_else(|| unsupported("the selected object's content span is invalid"))?;
    let prefix = format!(
        "q\n{} {} {} {} {} {} cm\n",
        number_text(matrix[0]),
        number_text(matrix[1]),
        number_text(matrix[2]),
        number_text(matrix[3]),
        number_text(matrix[4]),
        number_text(matrix[5]),
    );
    let mut wrapped = Vec::with_capacity(prefix.len() + original.len() + 4);
    wrapped.extend_from_slice(prefix.as_bytes());
    wrapped.extend_from_slice(original);
    wrapped.extend_from_slice(b"\nQ\n");
    Ok(wrapped)
}

fn finish_page(_doc: &Document, page: u32, before: Vec<u8>, after: Vec<u8>) -> EditTransaction {
    EditTransaction {
        pages: vec![PageSnapshot {
            page,
            before,
            after,
        }],
        ..EditTransaction::default()
    }
}

// ---------------------------------------------------------------------------
// Font handling
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base14 {
    Helvetica,
    HelveticaBold,
    HelveticaOblique,
    HelveticaBoldOblique,
    TimesRoman,
    TimesBold,
    TimesItalic,
    TimesBoldItalic,
    Courier,
    CourierBold,
    CourierOblique,
    CourierBoldOblique,
}

impl Base14 {
    const fn name(self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::HelveticaOblique => "Helvetica-Oblique",
            Self::HelveticaBoldOblique => "Helvetica-BoldOblique",
            Self::TimesRoman => "Times-Roman",
            Self::TimesBold => "Times-Bold",
            Self::TimesItalic => "Times-Italic",
            Self::TimesBoldItalic => "Times-BoldItalic",
            Self::Courier => "Courier",
            Self::CourierBold => "Courier-Bold",
            Self::CourierOblique => "Courier-Oblique",
            Self::CourierBoldOblique => "Courier-BoldOblique",
        }
    }

    fn from_family(family: &str, style: FontStyle) -> Self {
        match family.trim().to_ascii_lowercase().as_str() {
            "times" | "times-roman" | "serif" | "times new roman" => match style {
                FontStyle::Regular => Self::TimesRoman,
                FontStyle::Bold => Self::TimesBold,
                FontStyle::Italic => Self::TimesItalic,
                FontStyle::BoldItalic => Self::TimesBoldItalic,
            },
            "courier" | "mono" | "monospace" => match style {
                FontStyle::Regular => Self::Courier,
                FontStyle::Bold => Self::CourierBold,
                FontStyle::Italic => Self::CourierOblique,
                FontStyle::BoldItalic => Self::CourierBoldOblique,
            },
            _ => match style {
                FontStyle::Regular => Self::Helvetica,
                FontStyle::Bold => Self::HelveticaBold,
                FontStyle::Italic => Self::HelveticaOblique,
                FontStyle::BoldItalic => Self::HelveticaBoldOblique,
            },
        }
    }
}

fn is_standard_family(family: &str) -> bool {
    matches!(
        family.trim().to_ascii_lowercase().as_str(),
        "helvetica"
            | "sans"
            | "arial"
            | "times"
            | "times-roman"
            | "serif"
            | "times new roman"
            | "courier"
            | "mono"
            | "monospace"
    )
}

fn fallback_family(family: &str) -> &'static str {
    let mut sum = 0_u32;
    for byte in family.as_bytes() {
        sum = sum.wrapping_add(u32::from(*byte));
    }
    match sum % 3 {
        0 => "Helvetica",
        1 => "Times",
        _ => "Courier",
    }
}

struct ResourceName {
    name: String,
    resolution: FontResolution,
    shear: f64,
}

fn resources_id(doc: &mut Document, page_id: ObjectId) -> Result<ObjectId> {
    let resources = doc
        .inner
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Resources").ok().cloned());
    match resources {
        Some(Object::Reference(id)) => Ok(id),
        Some(Object::Dictionary(dict)) => {
            let id = add_object_checked(&mut doc.inner, Object::Dictionary(dict))?;
            if let Ok(page) = doc.inner.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            Ok(id)
        }
        Some(_) => Err(unsupported("the page resources entry is not a dictionary")),
        None => {
            let id = add_object_checked(&mut doc.inner, Object::Dictionary(Dictionary::new()))?;
            if let Ok(page) = doc.inner.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            Ok(id)
        }
    }
}

fn resource_category(doc: &mut Document, resources: ObjectId, key: &[u8]) -> Dictionary {
    doc.inner
        .get_dictionary(resources)
        .ok()
        .and_then(|dict| dict.get(key).ok().cloned())
        .and_then(|object| resolved_dict_owned(&doc.inner, &object))
        .unwrap_or_default()
}

fn store_category(
    doc: &mut Document,
    resources: ObjectId,
    key: &[u8],
    dict: Dictionary,
) -> Result<()> {
    doc.inner
        .get_dictionary_mut(resources)
        .map_err(|_| unsupported("the page resources dictionary cannot be updated"))?
        .set(key, Object::Dictionary(dict));
    Ok(())
}

fn fresh_name(dict: &Dictionary, prefix: &str) -> String {
    for index in 0..10_000_u32 {
        let candidate = format!("{prefix}{index}");
        if !dict.has(candidate.as_bytes()) {
            return candidate;
        }
    }
    format!("{prefix}overflow")
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "font metrics are scaled to 1/1000 em and bounded"
)]
fn embed_true_type(
    doc: &mut Document,
    page_id: ObjectId,
    font_path: &Path,
    family: &str,
    style: FontStyle,
    catalog_name: &str,
    synthesize_italic: bool,
) -> Result<ResourceName> {
    let bytes = std::fs::read(font_path)
        .map_err(|err| MpdfuError::input_unavailable(font_path, err.to_string()))?;
    let metrics = parse_true_type(&bytes)
        .ok_or_else(|| unsupported("the selected system font is not a readable TrueType font"))?;
    let units = f64::from(metrics.units_per_em).max(1.0);
    let ascent = f64::from(metrics.ascender) * 1000.0 / units;
    let descent = f64::from(metrics.descender) * 1000.0 / units;
    let sanitized: String = catalog_name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let font_name = format!("MPFUF+{sanitized}");
    let first = 32_u8;
    let last = 255_u8;
    let mut widths: Vec<Object> = Vec::with_capacity(usize::from(last - first) + 1);
    for code in first..=last {
        let advance = metrics
            .glyph_for_code(&bytes, code)
            .and_then(|glyph| metrics.advance(glyph))
            .map_or(500.0, |value| f64::from(value) * 1000.0 / units);
        widths.push(number_object(advance.clamp(0.0, 2000.0)));
    }

    let file_dict = {
        let mut dict = Dictionary::new();
        dict.set(
            b"Length1",
            Object::Integer(i64::try_from(bytes.len()).unwrap_or(i64::MAX)),
        );
        dict
    };
    let file_id = add_object_checked(
        &mut doc.inner,
        Object::Stream(Stream::new(file_dict, bytes)),
    )?;
    let mut descriptor = Dictionary::new();
    descriptor.set(b"Type", Object::Name(b"FontDescriptor".to_vec()));
    descriptor.set(b"FontName", Object::Name(font_name.as_bytes().to_vec()));
    descriptor.set(b"Flags", Object::Integer(32));
    descriptor.set(
        b"FontBBox",
        Object::Array(vec![
            number_object(f64::from(metrics.bbox.0) * 1000.0 / units),
            number_object(f64::from(metrics.bbox.1) * 1000.0 / units),
            number_object(f64::from(metrics.bbox.2) * 1000.0 / units),
            number_object(f64::from(metrics.bbox.3) * 1000.0 / units),
        ]),
    );
    descriptor.set(b"ItalicAngle", Object::Integer(0));
    descriptor.set(b"Ascent", number_object(ascent));
    descriptor.set(b"Descent", number_object(descent));
    descriptor.set(b"CapHeight", number_object(ascent * 0.7));
    descriptor.set(b"StemV", Object::Integer(80));
    descriptor.set(b"FontFile2", Object::Reference(file_id));
    let descriptor_id = add_object_checked(&mut doc.inner, Object::Dictionary(descriptor))?;

    let resources = resources_id(doc, page_id)?;
    let mut fonts = resource_category(doc, resources, b"Font");
    let name = fresh_name(&fonts, "MPFUFT");
    let mut font = Dictionary::new();
    font.set(b"Type", Object::Name(b"Font".to_vec()));
    font.set(b"Subtype", Object::Name(b"TrueType".to_vec()));
    font.set(b"BaseFont", Object::Name(font_name.as_bytes().to_vec()));
    font.set(b"FirstChar", Object::Integer(i64::from(first)));
    font.set(b"LastChar", Object::Integer(i64::from(last)));
    font.set(b"Widths", Object::Array(widths));
    font.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    font.set(b"FontDescriptor", Object::Reference(descriptor_id));
    let font_id = add_object_checked(&mut doc.inner, Object::Dictionary(font));
    fonts.set(name.as_bytes(), Object::Reference(font_id?));
    store_category(doc, resources, b"Font", fonts)?;

    Ok(ResourceName {
        name,
        resolution: FontResolution {
            family: family.to_owned(),
            style,
            substituted_from: None,
            embedded: true,
            synthetic_italic: synthesize_italic,
        },
        shear: if synthesize_italic { 0.21 } else { 0.0 },
    })
}

fn resolve_font(
    doc: &mut Document,
    page_id: ObjectId,
    request: &FontRequest,
    catalog: &FontCatalog,
) -> Result<ResourceName> {
    if is_standard_family(&request.family) {
        let base = Base14::from_family(&request.family, request.style);
        let resources = resources_id(doc, page_id)?;
        let mut fonts = resource_category(doc, resources, b"Font");
        for (name, value) in &fonts {
            if let Some(dict) = resolved_dict_owned(&doc.inner, value) {
                if crate::document::dict_name(&doc.inner, &dict, b"BaseFont").as_deref()
                    == Some(base.name())
                {
                    return Ok(ResourceName {
                        name: crate::document::decode_pdf_name(name),
                        resolution: FontResolution {
                            family: request.family.clone(),
                            style: request.style,
                            substituted_from: None,
                            embedded: false,
                            synthetic_italic: false,
                        },
                        shear: 0.0,
                    });
                }
            }
        }
        let name = fresh_name(&fonts, "MPF");
        let mut dict = Dictionary::new();
        dict.set(b"Type", Object::Name(b"Font".to_vec()));
        dict.set(b"Subtype", Object::Name(b"Type1".to_vec()));
        dict.set(b"BaseFont", Object::Name(base.name().as_bytes().to_vec()));
        dict.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
        let id = add_object_checked(&mut doc.inner, Object::Dictionary(dict))?;
        fonts.set(name.as_bytes(), Object::Reference(id));
        store_category(doc, resources, b"Font", fonts)?;
        return Ok(ResourceName {
            name,
            resolution: FontResolution {
                family: request.family.clone(),
                style: request.style,
                substituted_from: None,
                embedded: false,
                synthetic_italic: false,
            },
            shear: 0.0,
        });
    }

    if let Some((system, synthesize_italic)) = catalog.find_style(&request.family, request.style) {
        if system
            .path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf"))
        {
            return embed_true_type(
                doc,
                page_id,
                &system.path,
                &request.family,
                request.style,
                &system.family,
                synthesize_italic,
            );
        }
    }

    let fallback = fallback_family(&request.family);
    let base = Base14::from_family(fallback, request.style);
    let resources = resources_id(doc, page_id)?;
    let mut fonts = resource_category(doc, resources, b"Font");
    let name = fresh_name(&fonts, "MPF");
    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"Font".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Type1".to_vec()));
    dict.set(b"BaseFont", Object::Name(base.name().as_bytes().to_vec()));
    dict.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let id = add_object_checked(&mut doc.inner, Object::Dictionary(dict))?;
    fonts.set(name.as_bytes(), Object::Reference(id));
    store_category(doc, resources, b"Font", fonts)?;
    Ok(ResourceName {
        name,
        resolution: FontResolution {
            family: fallback.to_owned(),
            style: request.style,
            substituted_from: Some(request.family.clone()),
            embedded: false,
            synthetic_italic: false,
        },
        shear: 0.0,
    })
}

fn collect_fonts(
    root: &Path,
    depth: usize,
    out: &mut Vec<SystemFont>,
    seen: &mut HashSet<PathBuf>,
) {
    if depth > 4 || out.len() >= MAX_CATALOG_FONTS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_CATALOG_FONTS {
            return;
        }
        let is_dir = path.is_dir();
        if !is_dir && !seen.insert(path.clone()) {
            continue;
        }
        if is_dir {
            collect_fonts(&path, depth + 1, out, seen);
            continue;
        }
        let extension = path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or_default();
        if !extension.eq_ignore_ascii_case("ttf") && !extension.eq_ignore_ascii_case("otf") {
            continue;
        }
        let family = path
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("font")
            .to_owned();
        out.push(SystemFont { family, path });
    }
}

// ---------------------------------------------------------------------------
// Image helpers
// ---------------------------------------------------------------------------

fn image_xobjects(doc: &Document, page: u32) -> Result<Vec<(String, ObjectId, Dictionary)>> {
    let page_id = page_id(doc, page)?;
    let resources = inherited_raw(&doc.inner, page_id, b"Resources")
        .and_then(|value| resolved_dict_owned(&doc.inner, &value));
    let Some(resources) = resources else {
        return Ok(Vec::new());
    };
    let Some(xobjects) = resources
        .get(b"XObject")
        .ok()
        .and_then(|value| resolved_dict_owned(&doc.inner, value))
    else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, value) in &xobjects {
        let Object::Reference(id) = value else {
            continue;
        };
        let Some(object) = doc.inner.get_object(*id).ok() else {
            continue;
        };
        let Some(dictionary) = crate::document::dict_of_object(object) else {
            continue;
        };
        if crate::document::dict_name(&doc.inner, dictionary, b"Subtype").as_deref()
            != Some("Image")
        {
            continue;
        }
        out.push((
            crate::document::decode_pdf_name(name),
            *id,
            dictionary.clone(),
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn image_dimensions(doc: &Document, dict: &Dictionary) -> (u32, u32) {
    let width = dict
        .get(b"Width")
        .ok()
        .and_then(|value| crate::document::int_value(&doc.inner, value))
        .unwrap_or(0);
    let height = dict
        .get(b"Height")
        .ok()
        .and_then(|value| crate::document::int_value(&doc.inner, value))
        .unwrap_or(0);
    (
        u32::try_from(width).unwrap_or(0),
        u32::try_from(height).unwrap_or(0),
    )
}

fn safe_file_name(name: &str) -> String {
    let base: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if base.is_empty() {
        "image".to_owned()
    } else {
        base
    }
}

// ---------------------------------------------------------------------------
// Document editing APIs
// ---------------------------------------------------------------------------

impl Document {
    fn staged_copy(&self) -> Document {
        Document {
            inner: self.inner.clone(),
            source_path: self.source_path.clone(),
            source_bytes: self.source_bytes.clone(),
            generation: self.generation,
            serialized: std::sync::Mutex::new(None),
            render_cache: std::sync::Mutex::new(None),
            linearized_hint: self.linearized_hint,
        }
    }

    /// Reopen this document from its current serialised bytes, preserving the
    /// original source path and the "was encrypted" hint. Used by the domain
    /// layer for whole-document checkpoints.
    ///
    /// # Errors
    /// Unsupported-input category when serialisation or parsing fails.
    pub fn fork_for_session(&self) -> Result<Document> {
        let bytes = self.to_bytes_for_inspection()?;
        let mut forked = Document::open_from_bytes(&bytes, None)?;
        forked.source_path.clone_from(&self.source_path);
        forked.linearized_hint = self.linearized_hint;
        Ok(forked)
    }

    /// Inspect the editable objects on one page.
    ///
    /// # Errors
    /// Usage error for an out-of-range page; unsupported-input category when
    /// the page content cannot be read.
    pub fn edit_page(&self, page: u32) -> Result<PageEditInfo> {
        self.require_in_range(&[page], "edit_page")?;
        let id = page_id(self, page)?;
        let content = page_content(self, id)?;
        let (found, mut warnings, no_text, many_paths) =
            find_objects(&self.inner, page, id, &content);
        let visible = visible_page_box(&self.inner, id);
        let mut objects = Vec::with_capacity(found.len());
        let mut counters = [0_usize; 3];
        let mut max_coverage = 0.0_f64;
        for item in found {
            let slot = match item.kind {
                EditableKind::Text => 0,
                EditableKind::Image => {
                    let area = item.bounds.width() * item.bounds.height();
                    let page_area = visible.width() * visible.height();
                    if page_area > 0.0 {
                        max_coverage = max_coverage.max(area / page_area);
                    }
                    1
                }
                EditableKind::Shape => 2,
            };
            counters[slot] += 1;
            let prefix = match item.kind {
                EditableKind::Text => "t",
                EditableKind::Image => "i",
                EditableKind::Shape => "s",
            };
            objects.push(EditableObject {
                id: format!("{prefix}{}", counters[slot] - 1),
                page,
                kind: item.kind,
                bounds: item.bounds,
                text: item.text,
                font_name: item.font_name,
                font_size: item.font_size,
                editable: item.editable,
                editability_issue: item.editability_issue,
            });
        }
        let non_editable = if no_text {
            if max_coverage >= 0.8 {
                Some(NonEditableReason::ImageOnly)
            } else if many_paths {
                Some(NonEditableReason::OutlinedText)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(reason) = non_editable {
            let guidance = match reason {
                NonEditableReason::ImageOnly => "it may be a scan; consider OCR or image tools",
                NonEditableReason::OutlinedText => {
                    "curved paths may be lettering; if so, rasterize before OCR, as dense vector artwork can trigger this heuristic"
                }
            };
            warnings.push(format!(
                "page {page} has no editable text layer ({}); {guidance}",
                reason.as_str()
            ));
        }
        Ok(PageEditInfo {
            page,
            objects,
            non_editable,
            warnings,
        })
    }

    /// Inspect every page for editable objects.
    ///
    /// # Errors
    /// Propagates any error from [`Document::edit_page`].
    pub fn all_edit_pages(&self) -> Result<Vec<PageEditInfo>> {
        let mut out = Vec::new();
        for page in 1..=self.page_count() {
            out.push(self.edit_page(page)?);
        }
        Ok(out)
    }

    /// Apply a transaction produced by one of the edit methods.
    ///
    /// # Errors
    /// Unsupported-input category when a page content stream cannot be updated.
    pub fn apply_transaction(&mut self, transaction: &EditTransaction) -> Result<()> {
        for snapshot in &transaction.pages {
            let id = page_id(self, snapshot.page)?;
            set_page_content(self, id, &snapshot.after)?;
        }
        for change in &transaction.geometry {
            self.write_geometry(change, false)?;
        }
        if !transaction.geometry.is_empty() {
            self.touch();
        }
        Ok(())
    }

    /// Revert a transaction, returning the document to its exact prior state.
    ///
    /// # Errors
    /// Unsupported-input category when a page content stream cannot be updated.
    pub fn revert_transaction(&mut self, transaction: &EditTransaction) -> Result<()> {
        for snapshot in &transaction.pages {
            let id = page_id(self, snapshot.page)?;
            set_page_content(self, id, &snapshot.before)?;
        }
        for change in transaction.geometry.iter().rev() {
            self.write_geometry(change, true)?;
        }
        if !transaction.geometry.is_empty() {
            self.touch();
        }
        Ok(())
    }

    /// Replace the plain text of one text object in place.
    ///
    /// Only the literal string operators inside that object change; its font,
    /// size, position, and every other object stay byte-identical.
    ///
    /// # Errors
    /// Usage error for an unknown id or an out-of-range page; unsupported-input
    /// category when the content stream cannot be updated.
    #[allow(
        clippy::too_many_arguments,
        reason = "one explicit argument per text property"
    )]
    pub fn edit_object_text(
        &mut self,
        page: u32,
        id: &str,
        text: &str,
        font: Option<&FontRequest>,
        size: Option<f64>,
        color: Option<[f64; 3]>,
    ) -> Result<EditTransaction> {
        if let Some(size) = size
            && (!size.is_finite() || !(1.0..=1000.0).contains(&size))
        {
            return Err(usage("font size must be between 1 and 1000 points"));
        }
        if let Some(color) = color {
            for component in color {
                if !component.is_finite() || !(0.0..=1.0).contains(&component) {
                    return Err(usage("colour components must be between 0 and 1"));
                }
            }
        }
        let page_object = page_id(self, page)?;
        let content = page_content(self, page_object)?;
        let found = self.locate_object(page, page_object, &content, id, EditableKind::Text)?;
        let (encoded, replaced) = win_ansi(text);
        if replaced > 0 {
            return Err(usage(
                "text contains characters that cannot be represented in WinAnsi; no edit was applied",
            ));
        }
        if font.is_none() && !found.winansi && encoded.iter().any(|byte| *byte >= 0x80) {
            return Err(usage(
                "the selected font has no verified WinAnsi mapping for non-ASCII text",
            ));
        }
        let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        let (strings, tf) = match &found.extra {
            Extra::Text { strings, tf } => (strings.clone(), tf.clone()),
            _ => return Err(unsupported("the selected object is not text")),
        };
        for (position, (start, end, _)) in strings.iter().enumerate() {
            let value = if position == 0 {
                format!("({})", escape_literal(&encoded))
            } else {
                "()".to_owned()
            };
            edits.push((*start, *end, value.into_bytes()));
        }
        let mut resolution = None;
        if let Some(request) = font {
            let catalog = FontCatalog::discover();
            let resource = resolve_font(self, page_object, request, &catalog)?;
            for ((name_start, name_end), _) in &tf {
                edits.push((
                    *name_start,
                    *name_end,
                    format!("/{}", resource.name).into_bytes(),
                ));
            }
            resolution = Some(resource.resolution);
        }
        if let Some(size) = size {
            for (_, (size_start, size_end)) in &tf {
                edits.push((*size_start, *size_end, number_text(size).into_bytes()));
            }
        }
        if let Some(color) = color {
            // The leading newline separates the injected operator from the
            // `BT` token (which ends exactly at `span.0 + 2`).
            let snippet = format!(
                "\n{} {} {} rg\n",
                number_text(color[0]),
                number_text(color[1]),
                number_text(color[2])
            );
            edits.push((found.span.0 + 2, found.span.0 + 2, snippet.into_bytes()));
        }
        let after = splice_bytes(&content, &edits);
        set_page_content(self, page_object, &after)?;
        let mut transaction = finish_page(self, page, content, after);
        if replaced > 0 {
            transaction.warnings.push(format!(
                "{replaced} character(s) were replaced with '?' because they are outside WinAnsi"
            ));
        }
        if let Some(resolution) = resolution {
            if let Some(notice) = resolution.notice() {
                transaction.warnings.push(notice);
            }
            transaction.fonts.push(resolution);
        }
        Ok(transaction)
    }

    /// Move objects by a page-space delta in points.
    ///
    /// # Errors
    /// Usage error for an unknown id, an out-of-range page, or a non-finite delta.
    pub fn move_objects(
        &mut self,
        page: u32,
        ids: &[String],
        dx: f64,
        dy: f64,
    ) -> Result<EditTransaction> {
        if !dx.is_finite() || !dy.is_finite() {
            return Err(usage("move deltas must be finite"));
        }
        self.transform_objects(page, ids, translate(dx, dy))
    }

    /// Resize objects about their own bounding-box centre.
    ///
    /// # Errors
    /// Usage error for an unknown id, an out-of-range page, or non-positive /
    /// non-finite factors.
    pub fn resize_objects(
        &mut self,
        page: u32,
        ids: &[String],
        sx: f64,
        sy: f64,
    ) -> Result<EditTransaction> {
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
            return Err(usage("resize factors must be finite and positive"));
        }
        self.transform_objects_multiple(page, ids, sx, sy)
    }

    fn transform_objects(
        &mut self,
        page: u32,
        ids: &[String],
        page_transform: Matrix,
    ) -> Result<EditTransaction> {
        let page_object = page_id(self, page)?;
        let content = page_content(self, page_object)?;
        let mut edits = Vec::new();
        for id in ids {
            let found = self.locate_object(page, page_object, &content, id, EditableKind::Text)?;
            let local = local_transform(found.base, page_transform);
            let (start, end) = found.span;
            let replacement = transformed_span(&content, found.span, local)?;
            edits.push((start, end, replacement));
        }
        let after = splice_bytes(&content, &edits);
        set_page_content(self, page_object, &after)?;
        Ok(finish_page(self, page, content, after))
    }

    fn transform_objects_multiple(
        &mut self,
        page: u32,
        ids: &[String],
        sx: f64,
        sy: f64,
    ) -> Result<EditTransaction> {
        let page_object = page_id(self, page)?;
        let content = page_content(self, page_object)?;
        let mut edits = Vec::new();
        for id in ids {
            let found = self.locate_object(page, page_object, &content, id, EditableKind::Text)?;
            let (start, end) = found.span;
            // `bounds` is already in page space; `scale_about` and
            // `local_transform` both expect page-space values.
            let center_x = f64::midpoint(found.bounds.x1, found.bounds.x2);
            let center_y = f64::midpoint(found.bounds.y1, found.bounds.y2);
            let local = local_transform(found.base, scale_about(sx, sy, center_x, center_y));
            let replacement = transformed_span(&content, found.span, local)?;
            edits.push((start, end, replacement));
        }
        let after = splice_bytes(&content, &edits);
        set_page_content(self, page_object, &after)?;
        Ok(finish_page(self, page, content, after))
    }

    /// Delete objects from a page.
    ///
    /// # Errors
    /// Usage error for an unknown id or an out-of-range page.
    pub fn delete_objects(&mut self, page: u32, ids: &[String]) -> Result<EditTransaction> {
        let page_object = page_id(self, page)?;
        let content = page_content(self, page_object)?;
        let mut edits = Vec::new();
        for id in ids {
            let found = self.locate_object(page, page_object, &content, id, EditableKind::Text)?;
            edits.push((found.span.0, found.span.1, b"\n".to_vec()));
        }
        let after = splice_bytes(&content, &edits);
        set_page_content(self, page_object, &after)?;
        Ok(finish_page(self, page, content, after))
    }

    /// Insert a new text box at an absolute page-space rectangle.
    ///
    /// # Errors
    /// Usage error for an invalid rectangle, empty text, or an out-of-range page.
    #[allow(
        clippy::too_many_arguments,
        reason = "one explicit argument per text property"
    )]
    pub fn insert_text(
        &mut self,
        page: u32,
        text: &str,
        bounds: PageBox,
        font: &FontRequest,
        size: f64,
        color: [f64; 3],
    ) -> Result<EditTransaction> {
        let bounds = finite_box(bounds, "text box")?;
        if text.is_empty() {
            return Err(usage("inserted text must not be empty"));
        }
        let (_, replaced) = win_ansi(text);
        if replaced > 0 {
            return Err(usage(
                "inserted text contains characters that cannot be represented in WinAnsi",
            ));
        }
        if !size.is_finite() || !(1.0..=1000.0).contains(&size) {
            return Err(usage("font size must be between 1 and 1000 points"));
        }
        for component in color {
            if !component.is_finite() || !(0.0..=1.0).contains(&component) {
                return Err(usage("colour components must be between 0 and 1"));
            }
        }
        let page_object = page_id(self, page)?;
        let content = page_content(self, page_object)?;
        let catalog = FontCatalog::discover();
        let resource = resolve_font(self, page_object, font, &catalog)?;
        let (encoded, replaced) = win_ansi(text);
        let anchor_x = bounds.x1;
        let anchor_y = bounds.y1;
        let matrix = [1.0, 0.0, resource.shear, 1.0, anchor_x, anchor_y];
        let snippet = format!(
            "q\n{} {} {} rg\nBT\n/{} {} Tf\n{} {} {} {} {} {} Tm\n({}) Tj\nET\nQ\n",
            number_text(color[0]),
            number_text(color[1]),
            number_text(color[2]),
            resource.name,
            number_text(size),
            number_text(matrix[0]),
            number_text(matrix[1]),
            number_text(matrix[2]),
            number_text(matrix[3]),
            number_text(matrix[4]),
            number_text(matrix[5]),
            escape_literal(&encoded),
        );
        let mut after = content.clone();
        after.extend_from_slice(snippet.as_bytes());
        set_page_content(self, page_object, &after)?;
        let mut transaction = finish_page(self, page, content, after);
        if replaced > 0 {
            transaction.warnings.push(format!(
                "{replaced} character(s) were replaced with '?' outside WinAnsi"
            ));
        }
        if let Some(notice) = resource.resolution.notice() {
            transaction.warnings.push(notice);
        }
        transaction.fonts.push(resource.resolution);
        Ok(transaction)
    }

    /// Insert an image file at an absolute page-space rectangle.
    ///
    /// JPEG and PNG files are supported locally; nothing is downloaded.
    ///
    /// # Errors
    /// Input-unavailable error when the file cannot be read; usage error for an
    /// invalid rectangle or unsupported image format.
    pub fn insert_image_file(
        &mut self,
        page: u32,
        path: &Path,
        bounds: PageBox,
    ) -> Result<EditTransaction> {
        let bounds = finite_box(bounds, "image rectangle")?;
        let bytes = std::fs::read(path)
            .map_err(|err| MpdfuError::input_unavailable(path, err.to_string()))?;
        self.insert_image_bytes(page, &bytes, bounds)
    }

    /// Insert raw JPEG or PNG bytes at an absolute page-space rectangle.
    ///
    /// # Errors
    /// Usage error for an invalid rectangle or an unrecognised image format.
    pub fn insert_image_bytes(
        &mut self,
        page: u32,
        bytes: &[u8],
        bounds: PageBox,
    ) -> Result<EditTransaction> {
        let bounds = finite_box(bounds, "image rectangle")?;
        let is_jpeg = bytes.starts_with(&[0xff, 0xd8, 0xff]);
        let is_png = bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]);
        if !is_jpeg && !is_png {
            return Err(usage("only JPEG and PNG images can be inserted"));
        }
        let (width, height, stream_bytes, filter, color_space) = if is_jpeg {
            let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
                .map_err(|err| usage(format!("the JPEG could not be decoded: {err}")))?;
            (
                image.width(),
                image.height(),
                bytes.to_vec(),
                Some("DCTDecode"),
                "DeviceRGB",
            )
        } else {
            let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
                .map_err(|err| usage(format!("the PNG could not be decoded: {err}")))?;
            let rgb = image.to_rgb8();
            (rgb.width(), rgb.height(), rgb.into_raw(), None, "DeviceRGB")
        };
        let page_object = page_id(self, page)?;
        let content = page_content(self, page_object)?;
        let mut dict = Dictionary::new();
        dict.set(b"Type", Object::Name(b"XObject".to_vec()));
        dict.set(b"Subtype", Object::Name(b"Image".to_vec()));
        dict.set(b"Width", Object::Integer(i64::from(width)));
        dict.set(b"Height", Object::Integer(i64::from(height)));
        dict.set(b"ColorSpace", Object::Name(color_space.as_bytes().to_vec()));
        dict.set(b"BitsPerComponent", Object::Integer(8));
        if let Some(filter) = filter {
            dict.set(b"Filter", Object::Name(filter.as_bytes().to_vec()));
        }
        let image_id = add_object_checked(
            &mut self.inner,
            Object::Stream(Stream::new(dict, stream_bytes)),
        )?;
        let resources = resources_id(self, page_object)?;
        let mut xobjects = resource_category(self, resources, b"XObject");
        let name = fresh_name(&xobjects, "MPImg");
        xobjects.set(name.as_bytes(), Object::Reference(image_id));
        store_category(self, resources, b"XObject", xobjects)?;
        let snippet = format!(
            "q\n{} 0 0 {} {} {} cm\n/{} Do\nQ\n",
            number_text(bounds.width()),
            number_text(bounds.height()),
            number_text(bounds.x1),
            number_text(bounds.y1),
            name,
        );
        let mut after = content.clone();
        after.extend_from_slice(snippet.as_bytes());
        set_page_content(self, page_object, &after)?;
        let mut transaction = finish_page(self, page, content, after);
        if filter.is_none() {
            transaction
                .warnings
                .push("PNG pixels were embedded uncompressed as DeviceRGB".to_owned());
        }
        Ok(transaction)
    }

    /// Set the media box, crop box, and rotation of one page structurally.
    ///
    /// # Errors
    /// Usage error for an out-of-range page or an invalid box; unsupported-input
    /// category when the page dictionary cannot be updated.
    pub fn set_page_geometry(
        &mut self,
        page: u32,
        geometry: &PageGeometry,
    ) -> Result<EditTransaction> {
        self.require_in_range(&[page], "set_page_geometry")?;
        // Validate every requested component before materialising or changing
        // the page dictionary. A bad later field must never leave an earlier
        // field applied without a transaction.
        let media_box = geometry
            .media_box
            .map(|value| finite_box(value, "media box"))
            .transpose()?;
        let crop_box = geometry
            .crop_box
            .map(|value| finite_box(value, "crop box"))
            .transpose()?;
        let id = page_id(self, page)?;
        materialize_page(&mut self.inner, id)?;
        let mut transaction = EditTransaction::default();
        if let Some(value) = media_box {
            transaction.geometry.push(self.write_box(
                page,
                id,
                GeometryKey::MediaBox,
                Some(value),
            )?);
        }
        if let Some(value) = crop_box {
            transaction.geometry.push(self.write_box(
                page,
                id,
                GeometryKey::CropBox,
                Some(value),
            )?);
        }
        if let Some(degrees) = geometry.rotation {
            let after = normalize_rotation(degrees);
            let before = crate::document::page_rotation(&self.inner, id);
            let dict = self
                .inner
                .get_dictionary_mut(id)
                .map_err(|_| unsupported("the page dictionary cannot be updated"))?;
            dict.set(b"Rotate", Object::Integer(i64::from(after)));
            transaction.geometry.push(GeometryChange {
                page,
                key: GeometryKey::Rotate,
                before: GeometryValue::Rotation(before),
                after: GeometryValue::Rotation(after),
            });
        }
        self.touch();
        Ok(transaction)
    }

    /// Apply one geometry update to several pages as one atomic edit.
    ///
    /// The operation is staged on a copy of the parsed document and committed
    /// only after every selected page succeeds.
    ///
    /// # Errors
    /// Usage error for an empty, duplicate, or out-of-range page selection or
    /// invalid geometry; unsupported-input error when a page dictionary
    /// cannot be updated.
    pub fn set_pages_geometry(
        &mut self,
        pages: &[u32],
        geometry: &PageGeometry,
    ) -> Result<EditTransaction> {
        if pages.is_empty() {
            return Err(usage("no pages are selected for the geometry change"));
        }
        self.require_in_range(pages, "set_pages_geometry")?;
        let unique: HashSet<u32> = pages.iter().copied().collect();
        if unique.len() != pages.len() {
            return Err(usage("page numbers must not repeat"));
        }
        if let Some(value) = geometry.media_box {
            finite_box(value, "media box")?;
        }
        if let Some(value) = geometry.crop_box {
            finite_box(value, "crop box")?;
        }

        let mut staged = self.staged_copy();
        let mut combined = EditTransaction::default();
        for page in pages {
            let transaction = staged.set_page_geometry(*page, geometry)?;
            combined.geometry.extend(transaction.geometry);
            combined.pages.extend(transaction.pages);
            combined.fonts.extend(transaction.fonts);
            combined.warnings.extend(transaction.warnings);
        }
        *self = staged;
        Ok(combined)
    }

    fn write_box(
        &mut self,
        page: u32,
        id: ObjectId,
        key: GeometryKey,
        value: Option<PageBox>,
    ) -> Result<GeometryChange> {
        let name: &[u8] = match key {
            GeometryKey::MediaBox => b"MediaBox",
            GeometryKey::CropBox => b"CropBox",
            GeometryKey::Rotate => b"Rotate",
        };
        let before = self
            .inner
            .get_dictionary(id)
            .ok()
            .and_then(|dict| dict.get(name).ok())
            .and_then(|raw| box_from_array(&self.inner, raw));
        {
            let dict = self
                .inner
                .get_dictionary_mut(id)
                .map_err(|_| unsupported("the page dictionary cannot be updated"))?;
            match value {
                Some(box_value) => {
                    dict.set(
                        name,
                        Object::Array(vec![
                            number_object(box_value.x1),
                            number_object(box_value.y1),
                            number_object(box_value.x2),
                            number_object(box_value.y2),
                        ]),
                    );
                }
                None => {
                    let _ = dict.remove(name);
                }
            }
        }
        Ok(GeometryChange {
            page,
            key,
            before: GeometryValue::Box(before),
            after: GeometryValue::Box(value),
        })
    }

    fn write_geometry(&mut self, change: &GeometryChange, revert: bool) -> Result<()> {
        self.require_in_range(&[change.page], "geometry change")?;
        let id = page_id(self, change.page)?;
        materialize_page(&mut self.inner, id)?;
        let value = if revert {
            &change.before
        } else {
            &change.after
        };
        let dict = self
            .inner
            .get_dictionary_mut(id)
            .map_err(|_| unsupported("the page dictionary cannot be updated"))?;
        let name: &[u8] = match change.key {
            GeometryKey::MediaBox => b"MediaBox",
            GeometryKey::CropBox => b"CropBox",
            GeometryKey::Rotate => b"Rotate",
        };
        match value {
            GeometryValue::Box(Some(box_value)) => {
                dict.set(
                    name,
                    Object::Array(vec![
                        number_object(box_value.x1),
                        number_object(box_value.y1),
                        number_object(box_value.x2),
                        number_object(box_value.y2),
                    ]),
                );
            }
            GeometryValue::Box(None) => {
                let _ = dict.remove(name);
            }
            GeometryValue::Rotation(degrees) => {
                dict.set(
                    name,
                    Object::Integer(i64::from(normalize_rotation(*degrees))),
                );
            }
        }
        self.touch();
        Ok(())
    }

    /// List embedded images from every page's resource dictionary.
    ///
    /// # Errors
    /// Unsupported-input category when a resource dictionary cannot be read.
    pub fn embedded_images(&self) -> Result<Vec<EmbeddedImage>> {
        self.embedded_images_with_check(|| Ok(()))
    }

    /// List embedded images while checking cancellation or policy before each
    /// page's resource dictionary is inspected.
    ///
    /// # Errors
    /// Unsupported-input category when a resource dictionary cannot be read,
    /// or any error returned by `check`.
    pub fn embedded_images_with_check<F>(&self, mut check: F) -> Result<Vec<EmbeddedImage>>
    where
        F: FnMut() -> Result<()>,
    {
        let mut out = Vec::new();
        for page in 1..=self.page_count() {
            check()?;
            for (name, id, dict) in image_xobjects(self, page)? {
                let (width, height) = image_dimensions(self, &dict);
                if width == 0 || height == 0 {
                    continue;
                }
                let filter = crate::document::dict_name(&self.inner, &dict, b"Filter");
                let object = self.inner.get_object(id).ok();
                let raw = match object {
                    Some(Object::Stream(stream)) => stream.content.clone(),
                    _ => continue,
                };
                let format = match filter.as_deref() {
                    Some("DCTDecode") => ImageFormat::Jpeg,
                    Some("JPXDecode") => ImageFormat::Jpx,
                    _ => ImageFormat::Png,
                };
                let bytes = if format == ImageFormat::Png {
                    match encode_png(&raw, width, height, &dict) {
                        Some(bytes) => bytes,
                        None => continue,
                    }
                } else {
                    raw
                };
                out.push(EmbeddedImage {
                    page,
                    resource_name: name,
                    width_px: width,
                    height_px: height,
                    format,
                    bytes,
                });
            }
        }
        Ok(out)
    }

    /// Write every supported embedded image into `dir` and return the paths.
    ///
    /// # Errors
    /// I/O category when a file cannot be written.
    pub fn extract_images(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for image in self.embedded_images()? {
            let file_name = format!(
                "page{}-{}.{}",
                image.page,
                safe_file_name(&image.resource_name),
                image.format.extension()
            );
            let path = dir.join(file_name);
            write_atomic_with(&path, &image.bytes, &WriteOptions::new().overwrite())?;
            out.push(path);
        }
        Ok(out)
    }

    /// Locate an object by id, checking it has the expected kind.
    fn locate_object(
        &self,
        page: u32,
        page_object: ObjectId,
        content: &[u8],
        id: &str,
        _expected: EditableKind,
    ) -> Result<Found> {
        let (found, _, _, _) = find_objects(&self.inner, page, page_object, content);
        let info = self.edit_page(page)?;
        let position = info
            .objects
            .iter()
            .position(|object| object.id == id)
            .ok_or_else(|| usage(format!("no object '{id}' exists on page {page}")))?;
        let object = found
            .get(position)
            .cloned()
            .ok_or_else(|| unsupported("the object index does not match the page snapshot"))?;
        if !object.editable {
            return Err(unsupported(object.editability_issue.as_deref().unwrap_or(
                "the selected object's encoding or operators are not safely editable",
            )));
        }
        Ok(object)
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "image dimensions are bounded by the PDF stream header"
)]
fn encode_png(raw: &[u8], width: u32, height: u32, dict: &Dictionary) -> Option<Vec<u8>> {
    let bpc = dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|value| value.as_i64().ok())
        .unwrap_or(8);
    if bpc != 8 {
        return None;
    }
    let expected_rgb = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(3)?;
    let expected_gray = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    if raw.len() != expected_rgb && raw.len() != expected_gray {
        return None;
    }
    let image = if raw.len() == expected_rgb {
        image::RgbImage::from_raw(width, height, raw.to_vec())?
    } else {
        let gray = image::GrayImage::from_raw(width, height, raw.to_vec())?;
        image::DynamicImage::ImageLuma8(gray).to_rgb8()
    };
    let mut cursor = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    Some(cursor.into_inner())
}

// ---------------------------------------------------------------------------
// Minimal, self-contained TrueType metrics reader
// ---------------------------------------------------------------------------
//
// Only the few tables needed to embed a font as a simple TrueType font are
// read: `head`, `hhea`, `maxp`, `hmtx`, and the Unicode BMP `cmap` subtable.
// Keeping this reader in-tree avoids an additional third-party dependency for
// a bounded, well-specified parsing job.

#[derive(Debug, Clone)]
struct Cmap4 {
    segments: usize,
    end_codes: Vec<u16>,
    start_codes: Vec<u16>,
    deltas: Vec<u16>,
    range_offsets: Vec<u16>,
    range_offsets_at: usize,
}

#[derive(Debug, Clone)]
struct TtfMetrics {
    units_per_em: u16,
    ascender: i16,
    descender: i16,
    bbox: (i16, i16, i16, i16),
    advances: Vec<u16>,
    cmap: Option<Cmap4>,
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn i16_at(data: &[u8], offset: usize) -> Option<i16> {
    u16_at(data, offset).map(|value| i16::from_be_bytes(value.to_be_bytes()))
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn ttf_table(data: &[u8], tag: [u8; 4]) -> Option<(usize, usize)> {
    let count = usize::from(u16_at(data, 4)?);
    for index in 0..count {
        let record = 12_usize.checked_add(index.checked_mul(16)?)?;
        if data.get(record..record + 4)? == tag {
            let offset = usize::try_from(u32_at(data, record + 8)?).ok()?;
            let length = usize::try_from(u32_at(data, record + 12)?).ok()?;
            if offset.checked_add(length)? <= data.len() {
                return Some((offset, length));
            }
            return None;
        }
    }
    None
}

fn parse_cmap4(data: &[u8], table: usize) -> Option<Cmap4> {
    let count = usize::from(u16_at(data, table + 2)?);
    for index in 0..count {
        let record = table.checked_add(4)?.checked_add(index.checked_mul(8)?)?;
        let platform = u16_at(data, record)?;
        let encoding = u16_at(data, record + 2)?;
        let subtable = table.checked_add(usize::try_from(u32_at(data, record + 4)?).ok()?)?;
        if u16_at(data, subtable)? != 4 {
            continue;
        }
        if platform != 3 && platform != 0 {
            continue;
        }
        let _ = encoding;
        let segments = usize::from(u16_at(data, subtable + 6)?).checked_div(2)?;
        if segments == 0 || segments > 4096 {
            return None;
        }
        let ends_at = subtable.checked_add(14)?;
        let starts_at = subtable.checked_add(16)?.checked_add(segments * 2)?;
        let deltas_at = starts_at.checked_add(segments * 2)?;
        let offsets_at = deltas_at.checked_add(segments * 2)?;
        let glyph_array = offsets_at.checked_add(segments * 2)?;
        if glyph_array > data.len() {
            return None;
        }
        let mut end_codes = Vec::with_capacity(segments);
        let mut start_codes = Vec::with_capacity(segments);
        let mut deltas = Vec::with_capacity(segments);
        let mut range_offsets = Vec::with_capacity(segments);
        for segment in 0..segments {
            end_codes.push(u16_at(data, ends_at + segment * 2)?);
            start_codes.push(u16_at(data, starts_at + segment * 2)?);
            deltas.push(u16_at(data, deltas_at + segment * 2)?);
            range_offsets.push(u16_at(data, offsets_at + segment * 2)?);
        }
        return Some(Cmap4 {
            segments,
            end_codes,
            start_codes,
            deltas,
            range_offsets,
            range_offsets_at: offsets_at,
        });
    }
    None
}

impl Cmap4 {
    fn glyph(&self, data: &[u8], code: u16) -> Option<u16> {
        for index in 0..self.segments {
            if code > self.end_codes[index] {
                continue;
            }
            if code < self.start_codes[index] {
                return None;
            }
            let delta = self.deltas[index];
            if self.range_offsets[index] == 0 {
                return Some(code.wrapping_add(delta));
            }
            let position = self
                .range_offsets_at
                .checked_add(index * 2)?
                .checked_add(usize::from(self.range_offsets[index]))?
                .checked_add(usize::from(code - self.start_codes[index]) * 2)?;
            let glyph = u16_at(data, position)?;
            if glyph == 0 {
                return None;
            }
            return Some(glyph.wrapping_add(delta));
        }
        None
    }
}

impl TtfMetrics {
    fn glyph_for_code(&self, data: &[u8], code: u8) -> Option<u16> {
        let unicode = match code {
            0x80..=0x9f => win_ansi_unicode(code),
            other => u16::from(other),
        };
        self.cmap
            .as_ref()
            .and_then(|cmap| cmap.glyph(data, unicode))
    }

    fn advance(&self, glyph: u16) -> Option<u16> {
        self.advances.get(usize::from(glyph)).copied()
    }
}

/// Some `WinAnsi` high codes map to punctuation rather than Latin-1.
fn win_ansi_unicode(code: u8) -> u16 {
    match code {
        0x80 => 0x20ac,
        0x82 => 0x201a,
        0x83 => 0x0192,
        0x84 => 0x201e,
        0x85 => 0x2026,
        0x86 => 0x2020,
        0x87 => 0x2021,
        0x88 => 0x02c6,
        0x89 => 0x2030,
        0x8a => 0x0160,
        0x8b => 0x2039,
        0x8c => 0x0152,
        0x8e => 0x017d,
        0x91 => 0x2018,
        0x92 => 0x2019,
        0x93 => 0x201c,
        0x94 => 0x201d,
        0x95 => 0x2022,
        0x96 => 0x2013,
        0x97 => 0x2014,
        0x98 => 0x02dc,
        0x99 => 0x2122,
        0x9a => 0x0161,
        0x9b => 0x203a,
        0x9c => 0x0153,
        0x9e => 0x017e,
        0x9f => 0x0178,
        other => u16::from(other),
    }
}

const fn winansi_defined(code: u8) -> bool {
    !matches!(code, 0x81 | 0x8d | 0x8f | 0x90 | 0x9d)
}

fn parse_true_type(data: &[u8]) -> Option<TtfMetrics> {
    if data.get(0..4)? != [0, 1, 0, 0] && data.get(0..4)? != [b't', b't', b'c', b'f'] {
        return None;
    }
    let (head_at, _) = ttf_table(data, *b"head")?;
    let (hhea_at, _) = ttf_table(data, *b"hhea")?;
    let (maxp_at, _) = ttf_table(data, *b"maxp")?;
    let (hmtx_at, _) = ttf_table(data, *b"hmtx")?;
    let units_per_em = u16_at(data, head_at + 18)?;
    if !(16..=16384).contains(&units_per_em) {
        return None;
    }
    let ascender = i16_at(data, hhea_at + 4)?;
    let descender = i16_at(data, hhea_at + 6)?;
    let number_of_metrics = usize::from(u16_at(data, hhea_at + 34)?);
    let number_of_glyphs = usize::from(u16_at(data, maxp_at + 4)?);
    if number_of_metrics == 0 || number_of_glyphs == 0 || number_of_glyphs > 65535 {
        return None;
    }
    let mut advances = Vec::with_capacity(number_of_glyphs);
    for glyph in 0..number_of_glyphs {
        let metric = glyph.min(number_of_metrics - 1);
        advances.push(u16_at(data, hmtx_at + metric * 4)?);
    }
    let cmap = ttf_table(data, *b"cmap").and_then(|(offset, _)| parse_cmap4(data, offset));
    Some(TtfMetrics {
        units_per_em,
        ascender,
        descender,
        bbox: (
            i16_at(data, head_at + 36)?,
            i16_at(data, head_at + 38)?,
            i16_at(data, head_at + 40)?,
            i16_at(data, head_at + 42)?,
        ),
        advances,
        cmap,
    })
}

#[cfg(test)]
mod tests {
    use super::{FontCatalog, FontResolution, FontStyle, SystemFont};
    use std::path::PathBuf;

    #[test]
    fn system_font_style_resolution_selects_real_variants_or_only_synthesizes_italic()
    -> Result<(), String> {
        let catalog = FontCatalog {
            fonts: [
                ("ExampleSans", "ExampleSans.ttf"),
                ("ExampleSans-Bold", "ExampleSans-Bold.ttf"),
                ("ExampleSans-Italic", "ExampleSans-Italic.ttf"),
                ("ExampleSans-BoldItalic", "ExampleSans-BoldItalic.ttf"),
            ]
            .into_iter()
            .map(|(family, path)| SystemFont {
                family: family.to_owned(),
                path: PathBuf::from(path),
            })
            .collect(),
        };
        for (style, expected) in [
            (FontStyle::Regular, "ExampleSans"),
            (FontStyle::Bold, "ExampleSans-Bold"),
            (FontStyle::Italic, "ExampleSans-Italic"),
            (FontStyle::BoldItalic, "ExampleSans-BoldItalic"),
        ] {
            let Some((font, synthesized_italic)) = catalog.find_style("ExampleSans", style) else {
                return Err("matching font face was not selected".to_owned());
            };
            assert_eq!(font.family, expected);
            assert!(!synthesized_italic);
        }

        let regular_only = FontCatalog {
            fonts: vec![SystemFont {
                family: "ExampleSans".to_owned(),
                path: PathBuf::from("ExampleSans.ttf"),
            }],
        };
        assert!(
            regular_only
                .find_style("ExampleSans", FontStyle::Bold)
                .is_none()
        );
        assert_eq!(
            regular_only
                .find_style("ExampleSans", FontStyle::Italic)
                .map(|(font, synthesize)| (font.family.as_str(), synthesize)),
            Some(("ExampleSans", true))
        );
        let synthesized = FontResolution {
            family: "ExampleSans".to_owned(),
            style: FontStyle::Italic,
            substituted_from: None,
            embedded: true,
            synthetic_italic: true,
        };
        assert!(
            synthesized
                .notice()
                .is_some_and(|notice| notice.contains("synthesized"))
        );
        Ok(())
    }
}
