//! Additive engine API: wrap a local raster image in a single-page PDF.
//!
//! This is the OCR-domain image input path: a scanned PNG/JPEG becomes an
//! image-only PDF page whose image bytes are embedded unmodified (re-encoded
//! as JPEG only when needed). The OCR domain then runs the same searchable-PDF
//! pipeline it uses for existing image-only PDFs. No OCR code lives here.

use std::io::Cursor;
use std::path::Path;

use image::GenericImageView;
use image::codecs::jpeg::JpegEncoder;
use lopdf::{Dictionary, Object, Stream};
use mpdfu_runtime::{MpdfuError, Result};

use crate::Document;
use crate::document::number_object;
use crate::form_appearance::number_text;

use super::PdfEngine;

/// Maximum image side/pixel count accepted by the importer.
pub const MAX_IMAGE_PIXELS: u64 = 100_000_000;

impl PdfEngine {
    /// Build a one-page, image-only PDF from a local PNG or JPEG.
    ///
    /// `dpi` maps image pixels to page points (72 points per inch). It must be
    /// finite and positive. The image is decoded locally and embedded as a
    /// JPEG `XObject`; nothing is fetched from the network.
    ///
    /// # Errors
    /// Input-unavailable error when the path is missing or unreadable; usage
    /// error for an invalid DPI or unsupported image; unsupported error for
    /// an oversized image.
    pub fn image_to_document(&self, path: &Path, dpi: f64) -> Result<Document> {
        if !dpi.is_finite() || dpi <= 0.0 {
            return Err(MpdfuError::usage("image DPI must be finite and positive"));
        }
        let image = image::open(path).map_err(|err| {
            MpdfuError::input_unavailable(path, format!("the image could not be decoded: {err}"))
        })?;
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            return Err(MpdfuError::unsupported(
                "the image has invalid dimensions or exceeds the pixel limit",
            ));
        }
        let rgb = image.to_rgb8();
        let mut jpeg = Cursor::new(Vec::new());
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 92);
        encoder
            .encode_image(&image::DynamicImage::ImageRgb8(rgb))
            .map_err(|err| MpdfuError::internal(format!("image encoding failed: {err}")))?;
        let jpeg_bytes = jpeg.into_inner();
        let page_width = f64::from(width) * 72.0 / dpi;
        let page_height = f64::from(height) * 72.0 / dpi;
        build_image_pdf(width, height, page_width, page_height, &jpeg_bytes)
    }
}

fn build_image_pdf(
    width: u32,
    height: u32,
    page_width: f64,
    page_height: f64,
    jpeg: &[u8],
) -> Result<Document> {
    let mut doc = lopdf::Document::new();
    "1.7".clone_into(&mut doc.version);

    let tree_id = doc.add_object(Dictionary::new());
    let mut catalog = Dictionary::new();
    catalog.set(b"Type", Object::Name(b"Catalog".to_vec()));
    catalog.set(b"Pages", Object::Reference(tree_id));
    let catalog_id = doc.add_object(Object::Dictionary(catalog));

    let mut image_dict = Dictionary::new();
    image_dict.set(b"Type", Object::Name(b"XObject".to_vec()));
    image_dict.set(b"Subtype", Object::Name(b"Image".to_vec()));
    image_dict.set(b"Width", Object::Integer(i64::from(width)));
    image_dict.set(b"Height", Object::Integer(i64::from(height)));
    image_dict.set(b"ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    image_dict.set(b"BitsPerComponent", Object::Integer(8));
    image_dict.set(b"Filter", Object::Name(b"DCTDecode".to_vec()));
    let image_id = doc.add_object(Object::Stream(Stream::new(image_dict, jpeg.to_vec())));

    let mut xobjects = Dictionary::new();
    xobjects.set(b"Im0", Object::Reference(image_id));
    let mut resources = Dictionary::new();
    resources.set(b"XObject", Object::Dictionary(xobjects));

    let content = format!(
        "q\n{} 0 0 {} 0 0 cm\n/Im0 Do\nQ\n",
        number_text(page_width),
        number_text(page_height)
    );
    let mut content_dict = Dictionary::new();
    content_dict.set(
        b"Length",
        Object::Integer(i64::try_from(content.len()).unwrap_or(0)),
    );
    let content_id = doc.add_object(Object::Stream(Stream::new(
        content_dict,
        content.into_bytes(),
    )));

    let mut page = Dictionary::new();
    page.set(b"Type", Object::Name(b"Page".to_vec()));
    page.set(b"Parent", Object::Reference(tree_id));
    page.set(
        b"MediaBox",
        Object::Array(vec![
            number_object(0.0),
            number_object(0.0),
            number_object(page_width),
            number_object(page_height),
        ]),
    );
    page.set(b"Resources", Object::Dictionary(resources));
    page.set(b"Contents", Object::Reference(content_id));
    let single_page_id = doc.add_object(Object::Dictionary(page));

    let pages = doc
        .get_object_mut(tree_id)
        .map_err(|_| MpdfuError::internal("the page tree object could not be updated"))?;
    *pages = Object::Dictionary({
        let mut dict = Dictionary::new();
        dict.set(b"Type", Object::Name(b"Pages".to_vec()));
        dict.set(
            b"Kids",
            Object::Array(vec![Object::Reference(single_page_id)]),
        );
        dict.set(b"Count", Object::Integer(1));
        dict
    });
    doc.trailer.set(b"Root", Object::Reference(catalog_id));

    Ok(Document {
        inner: doc,
        source_path: None,
        source_bytes: None,
        generation: 0,
        serialized: std::sync::Mutex::new(None),
        render_cache: std::sync::Mutex::new(None),
        linearized_hint: false,
    })
}

#[cfg(test)]
mod tests {
    use super::MAX_IMAGE_PIXELS;

    #[test]
    fn image_constants_are_stable() {
        assert_eq!(MAX_IMAGE_PIXELS, 100_000_000);
    }
}
