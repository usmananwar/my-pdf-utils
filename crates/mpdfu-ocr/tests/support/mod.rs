//! Generated, copyright-free OCR fixtures.
//!
//! All pages are assembled from raw PDF syntax in memory. A "printed" page is
//! Helvetica text rendered by the engine at 300 dpi, so the OCR input is
//! clean machine-printed English without any third-party document or font
//! asset. Image-only pages embed locally generated JPEG bytes.

use std::fmt::Write as _;
use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbaImage};
use mpdfu_engine::Document;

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
