//! True redaction on [`Document`].
//!
//! Redaction here means **removal**, not drawing a black box over content.
//! For every targeted page the engine renders the page at high resolution,
//! covers the requested rectangles with opaque black pixels, and replaces
//! that page's content with a single full-page image `XObject`. The old
//! content stream, fonts, image `XObjects` and annotations become unreachable
//! and are removed by a document-wide garbage collection, together with
//! incremental-revision remnants (the output is a freshly written file).
//!
//! Document-level hidden data is scrubbed globally: the information
//! dictionary is replaced, XMP/`Names`/embedded files, optional-content
//! layers, outlines, forms, structure trees and every annotation are
//! removed. This is deliberately destructive: it is the only way to make a
//! "zero sentinel in any structure" guarantee. Unredacted pages keep their
//! original content streams and remain searchable, but text on a **redacted**
//! page becomes part of a raster image and is no longer searchable or
//! copyable. All of this is reported in [`RedactionSummary::warnings`].
//!
//! [`apply_permanent_whiteout`] is the integration hook for annotation
//! tools: a permanent whiteout calls the same pipeline as `redact`.

use std::collections::HashSet;

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::{MpdfuError, Result};

use crate::document::{Document, add_object_checked};
use crate::model::PageBox;

/// Default rasterisation resolution for redacted pages.
pub const DEFAULT_REDACTION_DPI: f64 = 240.0;

/// One rectangle to redact, in 1-based page and PDF point coordinates.
///
/// Coordinates use the PDF convention (origin at the bottom-left). `x`/`y`
/// are the lower-left corner and `width`/`height` are positive extents.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RedactionRect {
    /// 1-based page number.
    pub page: u32,
    /// Lower-left x in points.
    pub x: f64,
    /// Lower-left y in points.
    pub y: f64,
    /// Width in points.
    pub width: f64,
    /// Height in points.
    pub height: f64,
}

impl RedactionRect {
    /// Build a rectangle, validating only its local geometry.
    ///
    /// # Errors
    /// Usage error for a zero page, non-finite values, or a non-positive
    /// extent. Page bounds are checked by [`RedactionSpec::validate`].
    pub fn new(page: u32, x: f64, y: f64, width: f64, height: f64) -> Result<Self> {
        if page == 0 {
            return Err(MpdfuError::usage(
                "redaction page numbers are 1-based and must be at least 1",
            ));
        }
        for value in [x, y, width, height] {
            if !value.is_finite() {
                return Err(MpdfuError::usage(
                    "redaction rectangle values must be finite numbers",
                ));
            }
        }
        if width <= 0.0 || height <= 0.0 {
            return Err(MpdfuError::usage(
                "redaction rectangle width and height must be positive",
            ));
        }
        Ok(Self {
            page,
            x,
            y,
            width,
            height,
        })
    }

    /// Convert to an axis-aligned normalised box.
    #[must_use]
    pub const fn as_box(self) -> PageBox {
        PageBox {
            x1: self.x,
            y1: self.y,
            x2: self.x + self.width,
            y2: self.y + self.height,
        }
    }
}

/// All redaction rectangles plus the rasterisation resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct RedactionSpec {
    /// Rectangles to remove.
    pub rects: Vec<RedactionRect>,
    /// Rasterisation DPI for the affected pages.
    pub dpi: f64,
}

impl RedactionSpec {
    /// A specification with the default DPI.
    #[must_use]
    pub fn new(rects: Vec<RedactionRect>) -> Self {
        Self {
            rects,
            dpi: DEFAULT_REDACTION_DPI,
        }
    }

    /// Set the rasterisation DPI.
    #[must_use]
    pub const fn with_dpi(mut self, dpi: f64) -> Self {
        self.dpi = dpi;
        self
    }

    /// Validate geometry, page numbers and DPI against a document.
    ///
    /// # Errors
    /// Usage error for an empty selection, an out-of-range page, a
    /// rectangle outside its page, or a DPI outside `24..=600`.
    pub fn validate(&self, doc: &Document) -> Result<()> {
        if self.rects.is_empty() {
            return Err(MpdfuError::usage(
                "redact: at least one rectangle is required",
            ));
        }
        if !self.dpi.is_finite() || !(24.0..=600.0).contains(&self.dpi) {
            return Err(MpdfuError::usage(
                "redact: dpi must be a finite number between 24 and 600",
            ));
        }
        let pages = doc.inner.get_pages();
        for rect in &self.rects {
            RedactionRect::new(rect.page, rect.x, rect.y, rect.width, rect.height)?;
            let page_id = pages.get(&rect.page).ok_or_else(|| {
                MpdfuError::usage(format!(
                    "redact: page {} is out of range; the document has {} page(s)",
                    rect.page,
                    doc.page_count()
                ))
            })?;
            let info = doc.page_info(rect.page)?;
            let tolerance = 0.5;
            if rect.x < -tolerance
                || rect.y < -tolerance
                || rect.x + rect.width > info.width_points + tolerance
                || rect.y + rect.height > info.height_points + tolerance
            {
                return Err(MpdfuError::usage(format!(
                    "redact: rectangle on page {} must lie within {}x{} points",
                    rect.page, info.width_points, info.height_points
                )));
            }
            let _ = page_id;
        }
        Ok(())
    }
}

/// What one redaction run removed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RedactionSummary {
    /// Pages whose content was replaced by a raster image.
    pub pages_redacted: Vec<u32>,
    /// Number of rectangles applied.
    pub rectangles: usize,
    /// Annotations removed (including non-target pages).
    pub annotations_removed: usize,
    /// Embedded-file attachments removed.
    pub attachments_removed: usize,
    /// Metadata entries removed or replaced.
    pub metadata_entries_removed: usize,
    /// Objects removed by garbage collection.
    pub objects_removed: usize,
    /// Explicit statements of the destructive trade-offs.
    pub warnings: Vec<String>,
}

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Apply true redaction to this document in memory.
///
/// # Errors
/// Usage error for invalid rectangles; unsupported-input category when a
/// page cannot be rendered or the object graph cannot be rewritten.
pub fn redact_document(doc: &mut Document, spec: &RedactionSpec) -> Result<RedactionSummary> {
    spec.validate(doc)?;
    let mut summary = RedactionSummary {
        rectangles: spec.rects.len(),
        annotations_removed: count_annotations(doc),
        ..RedactionSummary::default()
    };

    // Render every affected page before any mutation, so all renders see
    // the same document generation.
    let mut pages: Vec<(u32, crate::model::RenderedPage, f64, f64)> = Vec::new();
    let mut seen = HashSet::new();
    for rect in &spec.rects {
        if !seen.insert(rect.page) {
            continue;
        }
        let info = doc.page_info(rect.page)?;
        let rendered = doc.render_page_at_dpi(rect.page, spec.dpi)?;
        pages.push((rect.page, rendered, info.width_points, info.height_points));
    }
    pages.sort_by_key(|(page, _, _, _)| *page);

    for (page_number, rendered, page_width, page_height) in &pages {
        let mut rgb = flatten_to_rgb(&rendered.rgba8);
        for rect in spec.rects.iter().filter(|rect| rect.page == *page_number) {
            paint_black(&mut rgb, rendered, *page_width, *page_height, rect);
        }
        let image_id = add_page_image(doc, rendered.width_px, rendered.height_px, rgb)?;
        replace_page_content(doc, *page_number, image_id, *page_width, *page_height)?;
        summary.pages_redacted.push(*page_number);
    }

    // Global scrub: annotations, metadata, attachments and hidden layers
    // are removed from every page so no sentinel can survive in a structure
    // outside the targeted rectangles.
    remove_annotations(doc)?;
    let (attachments, metadata) = scrub_document_structures(doc)?;
    summary.attachments_removed += attachments;
    summary.metadata_entries_removed += metadata;
    doc.inner.compress();
    let removed = doc.inner.prune_objects();
    summary.objects_removed = removed.len();
    summary.warnings.push(
        "redaction is destructive: annotations, attachments, metadata, outlines, forms and optional-content layers were removed from the whole document".to_owned(),
    );
    summary.warnings.push(
        "text on redacted pages was rasterised and is no longer searchable, selectable or accessible; unredacted pages keep their text".to_owned(),
    );
    doc.touch();
    Ok(summary)
}

/// Permanent-whiteout hook for annotation tools.
///
/// A whiteout that must be permanent calls this function instead of
/// leaving a removable annotation. It applies exactly the same redaction
/// pipeline as the CLI and GUI.
///
/// # Errors
/// Same categories as [`redact_document`].
pub fn apply_permanent_whiteout(
    doc: &mut Document,
    page: u32,
    box_rect: PageBox,
) -> Result<RedactionSummary> {
    let rect = RedactionRect::new(
        page,
        box_rect.x1,
        box_rect.y1,
        box_rect.width(),
        box_rect.height(),
    )?;
    redact_document(doc, &RedactionSpec::new(vec![rect]))
}

fn flatten_to_rgb(rgba8: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(rgba8.len() / 4 * 3);
    for pixel in rgba8.chunks_exact(4) {
        let alpha = f64::from(pixel[3]) / 255.0;
        for channel in pixel.iter().take(3) {
            let value = f64::from(*channel) * alpha + 255.0 * (1.0 - alpha);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the blend result is in 0..=255 by construction"
            )]
            rgb.push(value.round().clamp(0.0, 255.0) as u8);
        }
    }
    rgb
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "coordinates are clamped to the rendered pixel dimensions"
)]
fn paint_black(
    rgb: &mut [u8],
    rendered: &crate::model::RenderedPage,
    page_width: f64,
    page_height: f64,
    rect: &RedactionRect,
) {
    if page_width <= 0.0 || page_height <= 0.0 {
        return;
    }
    let scale_x = f64::from(rendered.width_px) / page_width;
    let scale_y = f64::from(rendered.height_px) / page_height;
    let width = rendered.width_px as usize;
    let height = rendered.height_px as usize;
    let left = (rect.x * scale_x).round().max(0.0) as usize;
    let right = ((rect.x + rect.width) * scale_x).round().max(0.0) as usize;
    let top = ((page_height - rect.y - rect.height) * scale_y)
        .round()
        .max(0.0) as usize;
    let bottom = ((page_height - rect.y) * scale_y).round().max(0.0) as usize;
    let left = left.min(width);
    let right = right.min(width).max(left);
    let top = top.min(height);
    let bottom = bottom.min(height).max(top);
    for row in top..bottom {
        for column in left..right {
            let index = (row * width + column) * 3;
            if index + 2 < rgb.len() {
                rgb[index] = 0;
                rgb[index + 1] = 0;
                rgb[index + 2] = 0;
            }
        }
    }
}

fn add_page_image(doc: &mut Document, width: u32, height: u32, rgb: Vec<u8>) -> Result<ObjectId> {
    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"XObject".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Image".to_vec()));
    dict.set(b"Width", Object::Integer(i64::from(width)));
    dict.set(b"Height", Object::Integer(i64::from(height)));
    dict.set(b"ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    dict.set(b"BitsPerComponent", Object::Integer(8));
    dict.set(
        "Length",
        Object::Integer(i64::try_from(rgb.len()).unwrap_or(i64::MAX)),
    );
    add_object_checked(&mut doc.inner, Object::Stream(Stream::new(dict, rgb)))
}

fn replace_page_content(
    doc: &mut Document,
    page_number: u32,
    image_id: ObjectId,
    width: f64,
    height: f64,
) -> Result<()> {
    let page_id = doc
        .inner
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or_else(|| usage(format!("page {page_number} is out of range")))?;
    let snippet = format!(
        "q\n{} 0 0 {} 0 0 cm\n/Rm0 Do\nQ\n",
        number_text(width),
        number_text(height)
    );
    let content_id = add_object_checked(
        &mut doc.inner,
        Object::Stream(Stream::new(Dictionary::new(), snippet.into_bytes())),
    )?;
    let mut resources = Dictionary::new();
    let mut xobjects = Dictionary::new();
    xobjects.set(b"Rm0", Object::Reference(image_id));
    resources.set(b"XObject", Object::Dictionary(xobjects));
    let page = doc
        .inner
        .get_dictionary_mut(page_id)
        .map_err(|_| usage("a redacted page dictionary cannot be updated"))?;
    page.set(b"Contents", Object::Reference(content_id));
    page.set(b"Resources", Object::Dictionary(resources));
    for key in [
        b"Annots".as_slice(),
        b"Metadata",
        b"PieceInfo",
        b"AA",
        b"Group",
        b"StructParents",
    ] {
        page.remove(key);
    }
    Ok(())
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "page dimensions are bounded by the engine's render caps"
)]
fn number_text(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn count_annotations(doc: &Document) -> usize {
    doc.inner
        .get_pages()
        .values()
        .filter_map(|page_id| doc.inner.objects.get(page_id))
        .filter_map(|object| object.as_dict().ok())
        .map(|page| match page.get(b"Annots") {
            Ok(Object::Array(entries)) => entries.len(),
            _ => 0,
        })
        .sum()
}

fn remove_annotations(doc: &mut Document) -> Result<()> {
    for page_id in doc.inner.get_pages().values().copied() {
        let page = doc
            .inner
            .get_dictionary_mut(page_id)
            .map_err(|_| usage("a page dictionary cannot be updated while scrubbing"))?;
        for key in [b"Annots".as_slice(), b"Metadata", b"PieceInfo", b"AA"] {
            page.remove(key);
        }
    }
    Ok(())
}

fn resolve_dict<'a>(doc: &'a lopdf::Document, value: &'a Object) -> Option<&'a Dictionary> {
    match value {
        Object::Reference(id) => doc.objects.get(id).and_then(|object| object.as_dict().ok()),
        Object::Dictionary(dict) => Some(dict),
        _ => None,
    }
}

fn scrub_document_structures(doc: &mut Document) -> Result<(usize, usize)> {
    let catalog_id = match doc.inner.trailer.get(b"Root") {
        Ok(Object::Reference(id)) => *id,
        _ => return Ok((0, 0)),
    };
    let mut attachments = 0usize;
    let mut metadata = 0usize;
    let names_value = doc
        .inner
        .get_dictionary(catalog_id)
        .ok()
        .and_then(|catalog| catalog.get(b"Names").ok().cloned());
    if let Some(names) = &names_value {
        if let Some(dict) = resolve_dict(&doc.inner, names) {
            if let Ok(embedded) = dict.get(b"EmbeddedFiles") {
                if let Some(files) = resolve_dict(&doc.inner, embedded) {
                    if let Ok(Object::Array(entries)) = files.get(b"Names") {
                        attachments += entries.len() / 2;
                    }
                }
            }
        }
    }
    {
        let catalog = doc
            .inner
            .get_dictionary_mut(catalog_id)
            .map_err(|_| usage("the document catalog cannot be updated while scrubbing"))?;
        for key in [
            b"Metadata".as_slice(),
            b"Names",
            b"Outlines",
            b"AcroForm",
            b"OCProperties",
            b"StructTreeRoot",
            b"AF",
            b"Perms",
            b"PageLabels",
        ] {
            if catalog.get(key).is_ok() {
                metadata += 1;
                catalog.remove(key);
            }
        }
    }
    let info_before = match doc.inner.trailer.get(b"Info") {
        Ok(Object::Reference(id)) => doc
            .inner
            .objects
            .get(id)
            .and_then(|object| object.as_dict().ok())
            .map_or(0, lopdf::Dictionary::len),
        Ok(Object::Dictionary(dict)) => dict.len(),
        _ => 0,
    };
    metadata += info_before;
    doc.inner.trailer.remove(b"Info");
    doc.inner.trailer.remove(b"ID");
    let mut info = Dictionary::new();
    info.set(
        b"Producer",
        Object::string_literal("my-pdf-utils redaction"),
    );
    let info_id = add_object_checked(&mut doc.inner, Object::Dictionary(info))?;
    doc.inner.trailer.set(b"Info", Object::Reference(info_id));
    doc.inner.trailer.set(
        b"ID",
        Object::Array(vec![
            Object::string_literal("mpdfu-redacted"),
            Object::string_literal("mpdfu-redacted"),
        ]),
    );
    Ok((attachments, metadata))
}

#[cfg(test)]
mod tests {
    use super::{RedactionRect, RedactionSpec};

    #[test]
    fn rectangles_validate_local_geometry() {
        assert!(RedactionRect::new(1, 10.0, 20.0, 30.0, 40.0).is_ok());
        assert!(RedactionRect::new(0, 10.0, 20.0, 30.0, 40.0).is_err());
        assert!(RedactionRect::new(1, 10.0, 20.0, 0.0, 40.0).is_err());
        assert!(RedactionRect::new(1, f64::NAN, 20.0, 30.0, 40.0).is_err());
        let rect = RedactionRect::new(1, 0.0, 0.0, 1.0, 1.0);
        assert!(rect.is_ok());
        if let Ok(rect) = rect {
            let spec = RedactionSpec::new(vec![rect]);
            assert!((spec.dpi - 240.0).abs() < f64::EPSILON);
        }
    }
}
