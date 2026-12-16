//! Serializable plain-data model returned by the engine.
//!
//! [`DocumentInfo`] and its sub-types contain no parser objects and no
//! references to files on disk, so frontends can pass them straight to a
//! JSON writer, a tree widget, or a log line. All fields are plain data
//! (`String`, numbers, `Vec`, `BTreeMap`) and every type derives
//! `serde::{Serialize, Deserialize}`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// An axis-aligned rectangle in PDF page space (points, origin bottom-left
/// as stored in the file). Coordinates are normalised so `x1 <= x2` and
/// `y1 <= y2` when built by the engine.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageBox {
    /// Left coordinate.
    pub x1: f64,
    /// Bottom coordinate.
    pub y1: f64,
    /// Right coordinate.
    pub x2: f64,
    /// Top coordinate.
    pub y2: f64,
}

impl PageBox {
    /// Width in points (`x2 - x1` for a normalised box).
    #[must_use]
    pub fn width(&self) -> f64 {
        self.x2 - self.x1
    }

    /// Height in points (`y2 - y1` for a normalised box).
    #[must_use]
    pub fn height(&self) -> f64 {
        self.y2 - self.y1
    }
}

/// Inspection facts for one page.
///
/// `width_points`/`height_points` are the *effective* displayed size:
/// the crop box if present, else the media box, with width and height
/// swapped for 90/270 degree rotations. They are `0.0` when the page
/// carries no usable box at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageInfo {
    /// 1-based page number in current document order.
    pub page_number: u32,
    /// Media box (may be inherited from the page tree), if any.
    pub media_box: Option<PageBox>,
    /// Crop box (may be inherited), if any.
    pub crop_box: Option<PageBox>,
    /// Rotation in degrees, normalised into `0..360`.
    pub rotation_degrees: i32,
    /// Effective width in points (see type docs).
    pub width_points: f64,
    /// Effective height in points (see type docs).
    pub height_points: f64,
    /// Number of annotations listed on this page.
    pub annotation_count: usize,
}

/// Encryption facts about a document as opened.
///
/// `encrypted` is true when the file was password protected, including
/// when it has already been decrypted in memory with a correct password.
/// Version/revision/key length come from the encryption dictionary (or
/// the parser's stored encryption state after decryption). No key
/// material and no password material is ever exposed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EncryptionInfo {
    /// Whether the document was encrypted.
    pub encrypted: bool,
    /// Encryption dictionary `/V` value, if known.
    pub version: Option<i64>,
    /// Encryption dictionary `/R` value, if known.
    pub revision: Option<i64>,
    /// Key length in bits (`/Length`), if recorded.
    pub key_length_bits: Option<i64>,
}

/// One document outline (bookmark) entry, flattened in display order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineEntry {
    /// Entry title text.
    pub title: String,
    /// 1-based target page number, when the destination resolves to a
    /// page of this document.
    pub page_number: Option<u32>,
    /// Nesting level, starting at 1.
    pub level: u32,
}

/// One annotation found on a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotationInfo {
    /// 1-based number of the page carrying the annotation.
    pub page_number: u32,
    /// Annotation subtype name (for example `Text`, `Link`, `Widget`),
    /// or `Unknown` when the annotation has no readable subtype.
    pub subtype: String,
    /// Annotation rectangle in page space, if present and well formed.
    pub rect: Option<PageBox>,
    /// Annotation title (`/T`) text, if present.
    pub title: Option<String>,
    /// Annotation contents (`/Contents`) text, if present.
    pub contents: Option<String>,
}

/// One interactive form field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormFieldInfo {
    /// Fully qualified field name (dot-joined parent names).
    pub name: String,
    /// Field type name from `/FT` (for example `Tx`, `Btn`, `Ch`, `Sig`),
    /// or empty when the field declares no type.
    pub field_type: String,
    /// Current field value rendered as plain text, when present.
    pub value: Option<String>,
}

/// One embedded file (attachment).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedFileInfo {
    /// Attachment name.
    pub name: String,
    /// Human-readable description (`/Desc`), if present.
    pub description: Option<String>,
    /// Declared media type from the embedded stream parameters, if any.
    pub mime_type: Option<String>,
}

/// Document information dictionary metadata as plain text.
///
/// Standard fields are decoded text strings. `custom` holds every other
/// entry: text-decodable values become their decoded string and other
/// values become a short plain-language summary, so the map is always
/// safe to serialise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DocumentMetadata {
    /// `/Title`.
    pub title: Option<String>,
    /// `/Author`.
    pub author: Option<String>,
    /// `/Subject`.
    pub subject: Option<String>,
    /// `/Keywords`.
    pub keywords: Option<String>,
    /// `/Creator`.
    pub creator: Option<String>,
    /// `/Producer`.
    pub producer: Option<String>,
    /// `/CreationDate` (still in PDF date format text).
    pub creation_date: Option<String>,
    /// `/ModDate` (still in PDF date format text).
    pub modification_date: Option<String>,
    /// `/Trapped` value (`True`, `False`, or `Unknown` when recorded).
    pub trapped: Option<String>,
    /// Non-standard information entries, by key.
    pub custom: BTreeMap<String, String>,
}

/// Full inspection result for one document.
///
/// Build one with [`crate::Document::inspect`] or
/// [`crate::PdfEngine::inspect_document`]; construct a default value for
/// tests with `DocumentInfo { page_count, ..Default::default() }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent inspection fact about one document"
)]
pub struct DocumentInfo {
    /// Number of pages.
    pub page_count: u32,
    /// Per-page facts, in document order.
    pub pages: Vec<PageInfo>,
    /// PDF version string from the file header (for example `1.7`).
    pub pdf_version: String,
    /// Whether a linearization dictionary was detected.
    pub linearized: bool,
    /// Whether the catalog marks the document as tagged (`/Marked true`).
    pub tagged: bool,
    /// Encryption facts (see [`EncryptionInfo`]).
    pub encryption: EncryptionInfo,
    /// Outline entries in display order.
    pub outlines: Vec<OutlineEntry>,
    /// Every annotation, grouped by page order.
    pub annotations: Vec<AnnotationInfo>,
    /// Interactive form fields.
    pub form_fields: Vec<FormFieldInfo>,
    /// Whether the document carries an `AcroForm` or any form field/widget.
    pub has_form: bool,
    /// Whether any signature dictionary or signature field was found.
    pub has_signatures: bool,
    /// Embedded files (attachments).
    pub embedded_files: Vec<EmbeddedFileInfo>,
    /// Document information dictionary metadata.
    pub metadata: DocumentMetadata,
}

/// How duplicate form-field names are handled when documents are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FormFieldCollisionPolicy {
    /// Keep every field; the second and later occurrences of a name are
    /// renamed to unique names (the default).
    #[default]
    Rename,
    /// Drop the interactive form entirely (the `AcroForm` entry and every
    /// widget annotation attached to a page).
    Drop,
    /// Keep the fields exactly as they are; duplicate names may remain.
    Keep,
}

/// One duplicated form-field name found in a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormFieldCollision {
    /// The fully qualified field name that occurs more than once.
    pub name: String,
    /// How many terminal fields carry this name.
    pub occurrences: usize,
}

/// One field renamed by a collision pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormFieldRename {
    /// Name before renaming.
    pub from: String,
    /// Unique name after renaming.
    pub to: String,
}

/// Result of [`crate::Document::resolve_form_field_collisions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FormFieldCollisionReport {
    /// Duplicate names found before any change, in first-seen order.
    pub collisions: Vec<FormFieldCollision>,
    /// Renames applied under the rename policy.
    pub renamed: Vec<FormFieldRename>,
    /// Number of form entries dropped under the drop policy (`0`
    /// otherwise).
    pub dropped_fields: usize,
}

/// Summary returned by a mutating page operation or a save.
///
/// `warnings` lists anything the operation could not fully preserve
/// (dropped outline targets, rebuilt outlines, a decrypted source saved
/// without encryption, and so on) instead of silently discarding it;
/// an empty list means nothing was known to be lost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationSummary {
    /// Page count before the operation.
    pub pages_before: u32,
    /// Page count after the operation.
    pub pages_after: u32,
    /// Loss or limitation notes produced by the operation.
    pub warnings: Vec<String>,
}

/// A physical page size in points (1 point = 1/72 inch), used when the
/// engine has to invent page geometry, such as for blank pages.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageSize {
    /// Width in points.
    pub width_points: f64,
    /// Height in points.
    pub height_points: f64,
}

impl PageSize {
    /// US Letter: 612 x 792 points.
    pub const LETTER: Self = Self {
        width_points: 612.0,
        height_points: 792.0,
    };

    /// ISO A4: 595 x 842 points (rounded to whole points).
    pub const A4: Self = Self {
        width_points: 595.0,
        height_points: 842.0,
    };
}

impl Default for PageSize {
    fn default() -> Self {
        Self::LETTER
    }
}

/// Options for [`crate::Document::render_page`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    /// Render resolution in dots per inch. Converted to a scale factor
    /// with `dpi / 72.0`.
    pub dpi: f64,
}

/// Default rendering resolution used by [`RenderOptions::default`].
pub const DEFAULT_RENDER_DPI: f64 = 150.0;

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            dpi: DEFAULT_RENDER_DPI,
        }
    }
}

impl RenderOptions {
    /// Options for an explicit DPI value.
    #[must_use]
    pub fn new(dpi: f64) -> Self {
        Self { dpi }
    }

    /// Scale factor relative to PDF user space (points).
    #[must_use]
    pub fn scale(&self) -> f64 {
        self.dpi / 72.0
    }
}

/// One rendered page as an uncompressed RGBA8 pixel buffer.
///
/// Rows are top-to-bottom, pixels are left-to-right, four bytes per
/// pixel (R, G, B, A), fully opaque where the page background was
/// painted. `rgba8.len()` is always `width_px * height_px * 4`.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedPage {
    /// 1-based page number that was rendered.
    pub page_number: u32,
    /// Image width in pixels.
    pub width_px: u32,
    /// Image height in pixels.
    pub height_px: u32,
    /// Resolution the page was rendered at, in DPI.
    pub dpi: f64,
    /// Scale factor relative to PDF points (`dpi / 72.0`).
    pub scale: f64,
    /// RGBA8 pixel bytes, row-major from the top-left corner.
    pub rgba8: Vec<u8>,
}

impl RenderedPage {
    /// Number of pixels (`width_px * height_px`), saturating on overflow.
    #[must_use]
    pub fn pixel_count(&self) -> usize {
        (self.width_px as usize).saturating_mul(self.height_px as usize)
    }
}
