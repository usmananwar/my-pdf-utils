//! Generated, copyright-free OCR fixtures.
//!
//! All pages are assembled from raw PDF syntax in memory. A "printed" page is
//! Helvetica text rendered by the engine at 300 dpi, so the OCR input is
//! clean machine-printed English without any third-party document or font
//! asset. Image-only pages embed locally generated JPEG bytes.
//!
//! The helper-locating and probe functions shared by the OCR test binaries
//! live here as well, so every end-to-end test resolves the local helper,
//! tessdata and options in exactly the same way.

use std::error::Error;
use std::fmt::Write as _;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GenericImage, GenericImageView, RgbaImage};
use mpdfu_engine::{Document, PdfEngine};
use mpdfu_ocr::{NoopObserver, OcrOptions, OcrTask, execute_task};
use mpdfu_runtime::OperationContext;

/// Fixture lines every printed page shows.
pub const LINES: &[&str] = &[
    "The quick brown fox jumps over the lazy dog",
    "Clean printed English words for recognition",
    "Searchable text layers align with the page image",
    "Local offline recognition needs no network access",
];

/// Words every English fixture must recognise (subset of [`LINES`]).
pub const EXPECTED_WORDS: &[&str] = &["quick", "fox", "dog", "searchable", "network"];

/// Build a PDF whose pages show `lines` as selectable Helvetica text.
#[must_use]
pub fn text_pdf(pages: u32, lines: &[&str]) -> Vec<u8> {
    let mut objects: Vec<(u32, Vec<u8>)> = Vec::new();
    objects.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
    let page_ids: Vec<u32> = (1..=pages).map(|index| 2 + index * 3).collect();
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects.push((
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.max(1)
        )
        .into_bytes(),
    ));
    for page_id in &page_ids {
        let content_id = page_id + 1;
        let font_id = page_id + 2;
        let mut content = String::from("BT /F1 10 Tf\n");
        for (index, line) in lines.iter().enumerate() {
            let y = 600.0 - f64::from(u32::try_from(index).unwrap_or(0)) * 18.0;
            let escaped = line
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            let _ = writeln!(content, "1 0 0 1 36 {y:.2} Tm ({escaped}) Tj");
        }
        content.push_str("ET\n");
        objects.push((
            *page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>"
            )
            .into_bytes(),
        ));
        objects.push((
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        ));
        objects.push((
            font_id,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ));
    }
    assemble(&objects)
}

/// Build a PDF whose pages are image-only, one JPEG per page.
#[must_use]
pub fn image_pdf(jpegs: &[Vec<u8>], width: u32, height: u32, dpi: f64) -> Vec<u8> {
    let mut objects: Vec<(u32, Vec<u8>)> = Vec::new();
    objects.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
    let page_ids: Vec<u32> = (1..=jpegs.len())
        .map(|index| 2 + (u32::try_from(index).unwrap_or(0) * 3))
        .collect();
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects.push((
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            jpegs.len().max(1)
        )
        .into_bytes(),
    ));
    let page_width = f64::from(width) * 72.0 / dpi;
    let page_height = f64::from(height) * 72.0 / dpi;
    for (index, page_id) in page_ids.iter().enumerate() {
        let image_id = page_id + 1;
        let content_id = page_id + 2;
        let content = format!("q\n{page_width:.4} 0 0 {page_height:.4} 0 0 cm\n/Im0 Do\nQ\n");
        objects.push((
            *page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_width:.4} {page_height:.4}] /Contents {content_id} 0 R /Resources << /XObject << /Im0 {image_id} 0 R >> >> >>"
            )
            .into_bytes(),
        ));
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpegs[index].len()
        )
        .into_bytes();
        image.extend_from_slice(&jpegs[index]);
        image.extend_from_slice(b"\nendstream");
        objects.push((image_id, image));
        objects.push((
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        ));
    }
    assemble(&objects)
}

/// Build an image-only PDF whose page dictionary carries explicit geometry:
/// a media box, an optional (possibly non-zero-origin) crop box and a
/// `/Rotate` value.
///
/// The raster itself is never pre-rotated or pre-clipped: the page shows the
/// whole image through the geometry, exactly the situation a scanned page
/// with rotation metadata produces, so the renderer — and therefore the OCR
/// pipeline — has to honour `/Rotate` and the crop box itself.
#[must_use]
pub fn image_pdf_geometry(
    jpegs: &[Vec<u8>],
    width: u32,
    height: u32,
    dpi: f64,
    crop_box: Option<[f64; 4]>,
    rotate: i32,
) -> Vec<u8> {
    let mut objects: Vec<(u32, Vec<u8>)> = Vec::new();
    objects.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
    let page_ids: Vec<u32> = (1..=jpegs.len())
        .map(|index| 2 + (u32::try_from(index).unwrap_or(0) * 3))
        .collect();
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects.push((
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            jpegs.len().max(1)
        )
        .into_bytes(),
    ));
    let page_width = f64::from(width) * 72.0 / dpi;
    let page_height = f64::from(height) * 72.0 / dpi;
    for (index, page_id) in page_ids.iter().enumerate() {
        let image_id = page_id + 1;
        let content_id = page_id + 2;
        let content = format!("q\n{page_width:.4} 0 0 {page_height:.4} 0 0 cm\n/Im0 Do\nQ\n");
        let crop = crop_box.map_or_else(String::new, |box_rect| {
            format!(
                " /CropBox [{} {} {} {}]",
                box_rect[0], box_rect[1], box_rect[2], box_rect[3]
            )
        });
        let rotation = if rotate == 0 {
            String::new()
        } else {
            format!(" /Rotate {rotate}")
        };
        objects.push((
            *page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_width:.4} {page_height:.4}]{crop}{rotation} /Contents {content_id} 0 R /Resources << /XObject << /Im0 {image_id} 0 R >> >> >>"
            )
            .into_bytes(),
        ));
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpegs[index].len()
        )
        .into_bytes();
        image.extend_from_slice(&jpegs[index]);
        image.extend_from_slice(b"\nendstream");
        objects.push((image_id, image));
        objects.push((
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        ));
    }
    assemble(&objects)
}

/// Render a text PDF page at 300 dpi to a clean RGBA image.
///
/// # Errors
/// Returns the engine error when the fixture cannot be opened or rendered.
pub fn render_text_page(
    pdf: &[u8],
    page: u32,
    dpi: f64,
) -> Result<DynamicImage, mpdfu_runtime::MpdfuError> {
    let doc = Document::open_from_bytes(pdf, None)?;
    let rendered = doc.render_page_at_dpi(page, dpi)?;
    RgbaImage::from_raw(rendered.width_px, rendered.height_px, rendered.rgba8)
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| {
            mpdfu_runtime::MpdfuError::internal(
                "the rendered fixture had an unexpected pixel buffer",
            )
        })
}

/// Encode an image as JPEG bytes for an image-only PDF.
///
/// # Errors
/// Returns an encoding error if the image cannot be encoded.
pub fn jpeg_bytes(image: &DynamicImage) -> Result<Vec<u8>, image::ImageError> {
    let mut cursor = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut cursor, 94).encode_image(image)?;
    Ok(cursor.into_inner())
}

/// Rotate an image clockwise by `degrees` around its centre with a forward
/// mapping (every source pixel is written to its destination).
///
/// This is deliberately a *different* implementation from the product's
/// `helper::deskew_image` (which inverse-maps every destination pixel), so
/// fixtures and measurements built with it cannot share a rotation bug with
/// the code under test. Pixels that land outside the canvas are dropped and
/// uncovered areas stay white.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "destination coordinates are bounds-checked before the cast"
)]
pub fn rotate_image(image: &DynamicImage, degrees: f64) -> DynamicImage {
    let (width, height) = image.dimensions();
    let mut canvas = white_background(width, height);
    let center_x = f64::from(width) / 2.0;
    let center_y = f64::from(height) / 2.0;
    let (sin, cos) = degrees.to_radians().sin_cos();
    for y in 0..height {
        for x in 0..width {
            let dx = f64::from(x) - center_x;
            let dy = f64::from(y) - center_y;
            // Forward clockwise rotation in screen coordinates (y grows down).
            let dest_x = center_x + dx * cos - dy * sin;
            let dest_y = center_y + dx * sin + dy * cos;
            if dest_x < 0.0 || dest_y < 0.0 {
                continue;
            }
            let dest_x = dest_x as u32;
            let dest_y = dest_y as u32;
            if dest_x >= width || dest_y >= height {
                continue;
            }
            canvas.put_pixel(dest_x, dest_y, image.get_pixel(x, y));
        }
    }
    canvas
}

fn white_background(width: u32, height: u32) -> DynamicImage {
    DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([255, 255, 255, 255]),
    ))
}

/// Measure the skew of text-like rows with an independent projection
/// profile: for each candidate angle the image is rotated with
/// [`rotate_image`] and the sum of squared dark-pixel counts per row is
/// scored; the best angle is the correction that makes the rows horizontal.
///
/// Returns the same convention as [`rotate_image`] (the clockwise angle to
/// apply), computed without any product code.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "angle steps and sample dimensions are small, bounded positive values"
)]
pub fn independent_skew(image: &DynamicImage) -> f64 {
    let scale = (400.0 / f64::from(image.width())).min(1.0);
    let width = ((f64::from(image.width()) * scale).max(1.0)) as u32;
    let height = ((f64::from(image.height()) * scale).max(1.0)) as u32;
    let sample = image.resize_exact(width, height, image::imageops::FilterType::Nearest);
    let mut best_score = f64::NEG_INFINITY;
    let mut best_angle = 0.0;
    let mut angle = -6.0_f64;
    while angle <= 6.0 + f64::EPSILON {
        let rotated = rotate_image(&sample, angle);
        let mut score = 0.0;
        for row in 0..rotated.height() {
            let mut count = 0_u32;
            for column in 0..rotated.width() {
                if rotated.get_pixel(column, row).0[0] < 160 {
                    count = count.saturating_add(1);
                }
            }
            score += f64::from(count) * f64::from(count);
        }
        if score > best_score {
            best_score = score;
            best_angle = angle;
        }
        angle += 0.25;
    }
    best_angle
}

fn assemble(objects: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (number, body) in objects {
        offsets.push((*number, out.len()));
        out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_start = out.len();
    let size = objects.iter().map(|(number, _)| *number).max().unwrap_or(0) + 1;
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

// ---------------------------------------------------------------------------
// Shared local-helper resolution and end-to-end probes
// ---------------------------------------------------------------------------

/// Path of the local helper executable from `MPDFU_TESSERACT`.
pub fn local_helper() -> Option<PathBuf> {
    std::env::var_os("MPDFU_TESSERACT").map(PathBuf::from)
}

/// Local tessdata directory holding `eng.traineddata`, from the environment
/// or the tessdata next to the explicit helper.
pub fn local_tessdata() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(dir) = std::env::var_os("TESSDATA_PREFIX").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let helper = local_helper()
        .ok_or("set MPDFU_TESSERACT or TESSDATA_PREFIX so the test can use local language data")?;
    let adjacent = helper
        .parent()
        .ok_or("the helper path has no parent directory")?
        .join("tessdata");
    if adjacent.join("eng.traineddata").is_file() {
        return Ok(adjacent);
    }
    Err("no local tessdata directory with eng.traineddata; set TESSDATA_PREFIX".into())
}

/// Options for a real 300 dpi helper run against the local helper.
pub fn options_for(helper: Option<&Path>) -> OcrOptions {
    let mut options = OcrOptions {
        dpi: 300,
        ..OcrOptions::default()
    };
    if let Some(path) = helper {
        options.helper = Some(path.to_path_buf());
    }
    options
}

/// Run one OCR task the way both frontends do.
pub fn run(
    input: &Path,
    options: OcrOptions,
) -> mpdfu_runtime::Result<mpdfu_runtime::CommandOutcome> {
    execute_task(
        &OcrTask::new(input, options),
        &OperationContext::new(),
        &mut NoopObserver,
    )
}

/// Raw content stream of one page of a PDF on disk.
pub fn page_content(path: &Path, page: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let doc = lopdf::Document::load(path)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    Ok(doc.get_page_content(id)?)
}

/// Render one page of a PDF at `dpi` so tests can inspect the real ink.
pub fn render_page(path: &Path, page: u32, dpi: f64) -> Result<DynamicImage, Box<dyn Error>> {
    let doc = PdfEngine::new().open(path, None)?;
    let rendered = doc.render_page_at_dpi(page, dpi)?;
    let image = image::RgbaImage::from_raw(rendered.width_px, rendered.height_px, rendered.rgba8)
        .ok_or("the rendered page had an unexpected pixel buffer")?;
    Ok(DynamicImage::ImageRgba8(image))
}

/// Text of the invisible layer: every `(word) Tj` literal in the content.
pub fn layer_text(content: &[u8]) -> String {
    let text = String::from_utf8_lossy(content);
    let mut out = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('(') {
            if let Some(end) = rest.find(") Tj") {
                out.push_str(&rest[..end]);
                out.push(' ');
            }
        }
    }
    out
}

fn resolved<'a>(doc: &'a lopdf::Document, object: &'a lopdf::Object) -> &'a lopdf::Object {
    match object {
        lopdf::Object::Reference(id) => doc.get_object(*id).unwrap_or(object),
        other => other,
    }
}

/// Raw bytes of the first image `XObject` on a page, so tests can prove the
/// original page image was not modified.
pub fn image_stream(path: &Path, page: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let doc = lopdf::Document::load(path)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    let page_dict = doc.get_object(id)?.as_dict()?;
    let resources = resolved(&doc, page_dict.get(b"Resources")?).as_dict()?;
    let xobjects = resolved(&doc, resources.get(b"XObject")?).as_dict()?;
    for (_, value) in xobjects {
        let object = resolved(&doc, value);
        if let lopdf::Object::Stream(stream) = object {
            return Ok(stream.content.clone());
        }
    }
    Err("no image XObject".into())
}
