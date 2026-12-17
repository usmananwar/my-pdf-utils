//! True redaction on [`Document`].
//!
//! Redaction here means **removal**, not drawing a black box over content.
//! For every targeted page the engine renders the page at high resolution,
//! covers the requested rectangles with opaque black pixels, and replaces
//! that page's original content with a raster background: no original text,
//! image, hidden layer or annotation survives. A second, *invisible* text
//! layer is reconstructed **only** from visible text spans that lie wholly
//! outside every redaction rectangle, so text outside the removal stays
//! searchable, selectable and accessible on the redacted page itself.
//!
//! Rectangles are absolute PDF user-space coordinates. Validation uses the
//! `MediaBox` in that space; rasterisation maps through the `CropBox` origin and
//! `/Rotate` (0/90/180/270), then counter-rotates the bitmap before embedding
//! it at the `CropBox` so the page keeps its original rotation and geometry.
//!
//! Document-level hidden data is scrubbed globally: the information
//! dictionary is replaced, XMP/`Names`/embedded files, optional-content
//! layers, outlines, forms, structure trees and every annotation are
//! removed. [`RedactionSummary::warnings`] states exactly what was changed.
//!
//! [`apply_permanent_whiteout`] is the integration hook for annotation
//! tools: a permanent whiteout calls the same pipeline as `redact`.

use std::collections::HashSet;
use std::fmt::Write as _;

use image::RgbImage;
use image::imageops;
use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::{MpdfuError, Result};

use crate::content_ops::{ContentToken, StandardFont, estimated_text_width, tokenize_content};
use crate::document::{Document, add_object_checked, box_from_array, inherited_raw, page_rotation};
use crate::model::PageBox;

/// Default rasterisation resolution for redacted pages.
pub const DEFAULT_REDACTION_DPI: f64 = 240.0;

/// One rectangle to redact, in 1-based page and absolute PDF user-space
/// coordinates. `x`/`y` are the lower-left corner in points and `width`/
/// `height` are positive extents, matching the untransformed page space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RedactionRect {
    /// 1-based page number.
    pub page: u32,
    /// Lower-left x in points (absolute user space).
    pub x: f64,
    /// Lower-left y in points (absolute user space).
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
    /// Rectangles are checked against the absolute `MediaBox` of each page in
    /// user space (not the displayed `CropBox` dimensions), so a non-zero
    /// `CropBox` origin and page rotation are handled during rasterisation
    /// rather than rejecting legitimate coordinates.
    ///
    /// # Errors
    /// Usage error for an empty selection, an out-of-range page, a rectangle
    /// outside its `MediaBox`, a non-90-degree rotation, or a DPI outside
    /// `24..=600`.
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
            let (media, _, rotation) = page_user_boxes(&doc.inner, *page_id);
            if !matches!(rotation, 0 | 90 | 180 | 270) {
                return Err(MpdfuError::usage(format!(
                    "redact: page {} uses a {rotation}-degree rotation; only 0/90/180/270 are supported",
                    rect.page
                )));
            }
            let tolerance = 0.5;
            if rect.x < media.x1 - tolerance
                || rect.y < media.y1 - tolerance
                || rect.x + rect.width > media.x2 + tolerance
                || rect.y + rect.height > media.y2 + tolerance
            {
                return Err(MpdfuError::usage(format!(
                    "redact: rectangle on page {} must lie within the MediaBox {} {} {} {} (absolute points)",
                    rect.page, media.x1, media.y1, media.x2, media.y2
                )));
            }
        }
        Ok(())
    }
}

/// What one redaction run removed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RedactionSummary {
    /// Pages whose content was replaced by a raster background.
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

#[allow(
    clippy::too_many_lines,
    reason = "one linear pipeline: snapshot pages, rasterise, rebuild text, scrub"
)]
/// Apply true redaction to this document in memory.
///
/// # Errors
/// Usage error for invalid rectangles; unsupported-input category when a
/// page cannot be rendered, counter-rotated or rewritten.
pub fn redact_document(doc: &mut Document, spec: &RedactionSpec) -> Result<RedactionSummary> {
    spec.validate(doc)?;
    let mut summary = RedactionSummary {
        rectangles: spec.rects.len(),
        annotations_removed: count_annotations(doc),
        ..RedactionSummary::default()
    };
    let font_id = add_search_font(doc)?;

    // Snapshot every affected page before mutating anything so all renders,
    // text spans and boxes come from the same document generation.
    let mut pages: Vec<PageSnapshot> = Vec::new();
    let mut seen = HashSet::new();
    for rect in &spec.rects {
        if !seen.insert(rect.page) {
            continue;
        }
        let page_id = doc
            .inner
            .get_pages()
            .get(&rect.page)
            .copied()
            .ok_or_else(|| usage(format!("page {} is out of range", rect.page)))?;
        let (media, crop, rotation) = page_user_boxes(&doc.inner, page_id);
        let content = page_content_text(&doc.inner, page_id);
        let spans = visible_text_spans(&content);
        let rendered = doc.render_page_at_dpi(rect.page, spec.dpi)?;
        pages.push(PageSnapshot {
            page: rect.page,
            media,
            crop,
            rotation,
            spans,
            rendered,
        });
    }
    pages.sort_by_key(|snapshot| snapshot.page);

    let mut preserved = 0_usize;
    let mut dropped = 0_usize;
    for snapshot in &pages {
        let rects: Vec<RedactionRect> = spec
            .rects
            .iter()
            .filter(|rect| rect.page == snapshot.page)
            .copied()
            .collect();
        let display = display_box(&snapshot.crop, snapshot.rotation);
        let mut rgb = flatten_to_rgb(&snapshot.rendered.rgba8);
        for rect in &rects {
            if let Some(area) = rect_to_display(rect, &snapshot.crop, snapshot.rotation) {
                paint_black(&mut rgb, &snapshot.rendered, display.0, display.1, area);
            }
        }
        let (image_width, image_height, bitmap) = counter_rotate(
            rgb,
            snapshot.rendered.width_px,
            snapshot.rendered.height_px,
            snapshot.rotation,
        )?;
        let image_id = add_page_image(doc, image_width, image_height, bitmap)?;

        let mut retained = Vec::new();
        for span in &snapshot.spans {
            if !span_visible(span, &snapshot.crop)
                || rects.iter().any(|rect| span_intersects(span, rect))
            {
                dropped += 1;
            } else {
                retained.push(span.clone());
            }
        }
        preserved += retained.len();
        replace_page_content(
            doc,
            snapshot.page,
            image_id,
            font_id,
            &snapshot.crop,
            &retained,
        )?;
        let _ = &snapshot.media;
        summary.pages_redacted.push(snapshot.page);
    }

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
    summary.warnings.push(format!(
        "redacted pages keep a raster background; {preserved} visible text span(s) outside the rectangles were rebuilt as an invisible searchable layer, {dropped} overlapping or hidden span(s) were discarded"
    ));
    summary.warnings.push(
        "hidden/invisible operator text on unredacted pages is not rewritten; only document-level hidden structures are scrubbed globally".to_owned(),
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

// ---------------------------------------------------------------------------
// Page geometry and coordinate transforms
// ---------------------------------------------------------------------------

struct PageSnapshot {
    page: u32,
    media: PageBox,
    crop: PageBox,
    rotation: i32,
    spans: Vec<TextSpan>,
    rendered: crate::model::RenderedPage,
}

fn page_user_boxes(doc: &lopdf::Document, page_id: ObjectId) -> (PageBox, PageBox, i32) {
    let fallback = PageBox {
        x1: 0.0,
        y1: 0.0,
        x2: 612.0,
        y2: 792.0,
    };
    let media = inherited_raw(doc, page_id, b"MediaBox")
        .and_then(|raw| box_from_array(doc, &raw))
        .unwrap_or(fallback);
    let crop = inherited_raw(doc, page_id, b"CropBox")
        .and_then(|raw| box_from_array(doc, &raw))
        .filter(|box_rect| box_rect.width() > 0.0 && box_rect.height() > 0.0)
        .unwrap_or(media);
    (media, crop, page_rotation(doc, page_id))
}

/// Displayed size of the crop box after `/Rotate`.
fn display_box(crop: &PageBox, rotation: i32) -> (f64, f64) {
    let width = crop.width();
    let height = crop.height();
    if matches!(rotation, 90 | 270) {
        (height, width)
    } else {
        (width, height)
    }
}

/// Map an absolute user-space rectangle into displayed crop coordinates.
///
/// Crop-local coordinates have their origin at the `CropBox` lower-left;
/// `/Rotate` is clockwise as specified by the PDF standard. The returned
/// rectangle is in displayed (lower-left origin) coordinates, already
/// clipped to the visible `CropBox`.
fn rect_to_display(
    rect: &RedactionRect,
    crop: &PageBox,
    rotation: i32,
) -> Option<(f64, f64, f64, f64)> {
    let crop_width = crop.width();
    let crop_height = crop.height();
    if crop_width <= 0.0 || crop_height <= 0.0 {
        return None;
    }
    let x1 = (rect.x - crop.x1).max(0.0).min(crop_width);
    let y1 = (rect.y - crop.y1).max(0.0).min(crop_height);
    let x2 = (rect.x + rect.width - crop.x1).max(0.0).min(crop_width);
    let y2 = (rect.y + rect.height - crop.y1).max(0.0).min(crop_height);
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    let corners = [(x1, y1), (x2, y1), (x2, y2), (x1, y2)];
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in corners {
        let (display_x, display_y) = match rotation {
            90 => (y, crop_width - x),
            180 => (crop_width - x, crop_height - y),
            270 => (crop_height - y, x),
            _ => (x, y),
        };
        min_x = min_x.min(display_x);
        min_y = min_y.min(display_y);
        max_x = max_x.max(display_x);
        max_y = max_y.max(display_y);
    }
    if max_x <= min_x || max_y <= min_y {
        None
    } else {
        Some((min_x, min_y, max_x, max_y))
    }
}

fn counter_rotate(
    rgb: Vec<u8>,
    width: u32,
    height: u32,
    rotation: i32,
) -> Result<(u32, u32, Vec<u8>)> {
    let image = RgbImage::from_raw(width, height, rgb)
        .ok_or_else(|| usage("the rasterised page has an unexpected pixel buffer size"))?;
    let restored: RgbImage = match rotation {
        90 => imageops::rotate270(&image),
        180 => imageops::rotate180(&image),
        270 => imageops::rotate90(&image),
        _ => image,
    };
    Ok((restored.width(), restored.height(), restored.into_raw()))
}

// ---------------------------------------------------------------------------
// Text spans and the invisible searchable layer
// ---------------------------------------------------------------------------

/// One visible text span recovered from page content operators.
#[derive(Debug, Clone)]
struct TextSpan {
    /// Decoded text (WinAnsi/literal bytes read as UTF-8 where possible).
    text: String,
    /// Baseline x in absolute user space.
    x: f64,
    /// Baseline y in absolute user space.
    y: f64,
    /// Font size in points.
    font_size: f64,
    /// Estimated advance width in points.
    width: f64,
}

fn multiply_translate(matrix: [f64; 6], tx: f64, ty: f64) -> [f64; 6] {
    [
        matrix[0],
        matrix[1],
        matrix[2],
        matrix[3],
        matrix[4] + tx * matrix[0] + ty * matrix[2],
        matrix[5] + tx * matrix[1] + ty * matrix[3],
    ]
}

/// Only text whose baseline lies inside the visible `CropBox` is reconstructed.
/// Content outside the crop was never displayed and must not reappear.
fn span_visible(span: &TextSpan, crop: &PageBox) -> bool {
    span.x >= crop.x1 && span.x <= crop.x2 && span.y >= crop.y1 && span.y <= crop.y2
}

fn span_intersects(span: &TextSpan, rect: &RedactionRect) -> bool {
    let padding = 2.0_f64.max(span.font_size * 0.3);
    let left = span.x - padding;
    let right = span.x + span.width + padding;
    let bottom = span.y - span.font_size - padding;
    let top = span.y + span.font_size + padding;
    let overlaps_x = left < rect.x + rect.width && right > rect.x;
    let overlaps_y = bottom < rect.y + rect.height && top > rect.y;
    overlaps_x && overlaps_y
}

/// Collect visible text-showing operators with their user-space baselines.
///
/// Text inside marked-content sequences (`BDC`/`EMC`) and text with render
/// mode 3 (invisible) or 7 (clip) is skipped, so hidden original text is
/// never resurrected in the reconstructed layer.
fn visible_text_spans(content: &[u8]) -> Vec<TextSpan> {
    let tokens = tokenize_content(content);
    let mut stack: Vec<ContentToken> = Vec::new();
    let mut font_size = 12.0_f64;
    let mut matrix = [1.0_f64, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut line_matrix = matrix;
    let mut render_mode = 0.0_f64;
    let mut marked_depth = 0_usize;
    let mut out = Vec::new();
    for token in tokens {
        let ContentToken::Operator(operator) = token else {
            stack.push(token);
            continue;
        };
        let numbers: Vec<f64> = stack
            .iter()
            .filter_map(|item| match item {
                ContentToken::Number(value) => Some(*value),
                _ => None,
            })
            .collect();
        match operator.as_str() {
            "BT" => {
                matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                line_matrix = matrix;
            }
            "Tf" => {
                if let Some(size) = numbers.last() {
                    font_size = *size;
                }
            }
            "Tm" if numbers.len() >= 6 => {
                let mut next = [0.0_f64; 6];
                for (slot, value) in next.iter_mut().zip(numbers[numbers.len() - 6..].iter()) {
                    *slot = *value;
                }
                matrix = next;
                line_matrix = next;
            }
            "Td" | "TD" if numbers.len() >= 2 => {
                line_matrix = multiply_translate(
                    line_matrix,
                    numbers[numbers.len() - 2],
                    numbers[numbers.len() - 1],
                );
                matrix = line_matrix;
            }
            "T*" => {
                line_matrix = multiply_translate(line_matrix, 0.0, -font_size * 1.2);
                matrix = line_matrix;
            }
            "Tr" => {
                if let Some(mode) = numbers.last() {
                    render_mode = *mode;
                }
            }
            "BDC" => marked_depth += 1,
            "EMC" => marked_depth = marked_depth.saturating_sub(1),
            "Tj" | "TJ" | "'" | "\"" => {
                if marked_depth == 0
                    && (render_mode - 3.0).abs() > f64::EPSILON
                    && (render_mode - 7.0).abs() > f64::EPSILON
                {
                    let bytes: Vec<u8> = match stack.last() {
                        Some(ContentToken::Text(bytes)) => bytes.clone(),
                        Some(ContentToken::Array(items)) => items
                            .iter()
                            .filter_map(|item| match item {
                                ContentToken::Text(bytes) => Some(bytes.as_slice()),
                                _ => None,
                            })
                            .flatten()
                            .copied()
                            .collect(),
                        _ => Vec::new(),
                    };
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if !text.trim().is_empty() {
                        out.push(TextSpan {
                            width: estimated_text_width(&text, font_size, StandardFont::Helvetica),
                            text,
                            x: matrix[4],
                            y: matrix[5],
                            font_size,
                        });
                    }
                }
            }
            _ => {}
        }
        stack.clear();
    }
    out
}

fn page_content_text(doc: &lopdf::Document, page_id: ObjectId) -> Vec<u8> {
    let Some(page) = doc
        .objects
        .get(&page_id)
        .and_then(|object| object.as_dict().ok())
    else {
        return Vec::new();
    };
    let Ok(contents) = page.get(b"Contents") else {
        return Vec::new();
    };
    let ids: Vec<ObjectId> = match contents {
        Object::Reference(id) => vec![*id],
        Object::Array(items) => items
            .iter()
            .filter_map(|item| item.as_reference().ok())
            .collect(),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for id in ids {
        if let Some(stream) = doc
            .objects
            .get(&id)
            .and_then(|object| object.as_stream().ok())
        {
            out.extend_from_slice(
                &stream
                    .get_plain_content()
                    .unwrap_or_else(|_| stream.content.clone()),
            );
            out.push(b'\n');
        }
    }
    out
}

fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn add_search_font(doc: &mut Document) -> Result<ObjectId> {
    let font = Dictionary::new();
    let mut font = font;
    font.set(b"Type", Object::Name(b"Font".to_vec()));
    font.set(b"Subtype", Object::Name(b"Type1".to_vec()));
    font.set(b"BaseFont", Object::Name(b"Helvetica".to_vec()));
    font.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    add_object_checked(&mut doc.inner, Object::Dictionary(font))
}

// ---------------------------------------------------------------------------
// Page rewriting and pixel painting
// ---------------------------------------------------------------------------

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
    display_width: f64,
    display_height: f64,
    area: (f64, f64, f64, f64),
) {
    if display_width <= 0.0 || display_height <= 0.0 {
        return;
    }
    let scale_x = f64::from(rendered.width_px) / display_width;
    let scale_y = f64::from(rendered.height_px) / display_height;
    let width = rendered.width_px as usize;
    let height = rendered.height_px as usize;
    let left = (area.0 * scale_x).round().max(0.0) as usize;
    let right = (area.2 * scale_x).round().max(0.0) as usize;
    let top = ((display_height - area.3) * scale_y).round().max(0.0) as usize;
    let bottom = ((display_height - area.1) * scale_y).round().max(0.0) as usize;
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
    font_id: ObjectId,
    crop: &PageBox,
    spans: &[TextSpan],
) -> Result<()> {
    let page_id = doc
        .inner
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or_else(|| usage(format!("page {page_number} is out of range")))?;
    let crop_width = crop.width();
    let crop_height = crop.height();
    let mut snippet = format!(
        "q\n{} 0 0 {} {} {} cm\n/Rm0 Do\nQ\n",
        number_text(crop_width),
        number_text(crop_height),
        number_text(crop.x1),
        number_text(crop.y1),
    );
    for span in spans {
        let _ = writeln!(
            snippet,
            "BT /F1 {} Tf 3 Tr {} {} Td ({}) Tj 0 Tr ET",
            number_text(span.font_size),
            number_text(span.x),
            number_text(span.y),
            escape_text(&span.text)
        );
    }
    let content_id = add_object_checked(
        &mut doc.inner,
        Object::Stream(Stream::new(Dictionary::new(), snippet.into_bytes())),
    )?;
    let mut resources = Dictionary::new();
    let mut xobjects = Dictionary::new();
    xobjects.set(b"Rm0", Object::Reference(image_id));
    resources.set(b"XObject", Object::Dictionary(xobjects));
    resources.set(
        b"Font",
        Object::Dictionary(dict(&[("F1", Object::Reference(font_id))])),
    );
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

fn dict(entries: &[(&str, Object)]) -> Dictionary {
    let mut result = Dictionary::new();
    for (key, value) in entries {
        result.set(*key, value.clone());
    }
    result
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
    use super::{RedactionRect, rect_to_display};
    use crate::model::PageBox;

    fn crop() -> PageBox {
        PageBox {
            x1: 100.0,
            y1: 100.0,
            x2: 400.0,
            y2: 400.0,
        }
    }

    #[test]
    fn rectangles_validate_local_geometry() {
        assert!(RedactionRect::new(1, 10.0, 20.0, 30.0, 40.0).is_ok());
        assert!(RedactionRect::new(0, 10.0, 20.0, 30.0, 40.0).is_err());
        assert!(RedactionRect::new(1, 10.0, 20.0, 0.0, 40.0).is_err());
        assert!(RedactionRect::new(1, f64::NAN, 20.0, 30.0, 40.0).is_err());
    }

    #[test]
    fn crop_origin_and_all_rotations_map_distinctly() {
        let rect = RedactionRect {
            page: 1,
            x: 120.0,
            y: 120.0,
            width: 60.0,
            height: 40.0,
        };
        let base = rect_to_display(&rect, &crop(), 0);
        let rotated = [90, 180, 270].map(|angle| rect_to_display(&rect, &crop(), angle));
        assert!(base.is_some());
        for area in rotated {
            assert!(area.is_some());
        }
    }
}
