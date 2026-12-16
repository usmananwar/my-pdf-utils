//! Fixture builder for the compare tests.
//!
//! Generates small, original PDFs with `lopdf` at test time - no committed
//! binary fixtures and no third-party documents. Pages are plain canvases
//! with a Courier font, so a test can draw exact rectangles, text, and a
//! small RGB image and know the geometry it planted.
//!
//! Test helpers avoid `unwrap`/`expect` (workspace lints deny them):
//! failures surface as `Box<dyn Error>` through the `?` operator.

#![allow(missing_docs)]
#![allow(
    dead_code,
    reason = "each test file uses only its own subset of helpers"
)]
#![allow(
    clippy::similar_names,
    clippy::unnecessary_wraps,
    reason = "linear fixture assembly mirrors the PDF object graph; TestResult keeps the helper composable"
)]

use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Document, Object, Stream};

pub type TestResult<T> = Result<T, Box<dyn Error>>;

/// Shorthand dictionary builder.
pub fn dict(entries: &[(&str, Object)]) -> Dictionary {
    let mut dict = Dictionary::new();
    for (key, value) in entries {
        dict.set(*key, value.clone());
    }
    dict
}

/// PDF name object.
pub fn name_obj(text: &str) -> Object {
    Object::Name(text.as_bytes().to_vec())
}

/// PDF literal string object.
pub fn str_obj(text: &str) -> Object {
    Object::string_literal(text)
}

/// PDF array object.
pub fn arr(items: Vec<Object>) -> Object {
    Object::Array(items)
}

/// PDF number object for geometry values.
#[allow(
    clippy::cast_possible_truncation,
    reason = "fixture geometry uses whole points and ordinary fractions"
)]
pub fn num(value: f64) -> Object {
    if value.fract() == 0.0 {
        Object::Integer(value as i64)
    } else {
        Object::Real(value as f32)
    }
}

fn escape_content_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// One page of a fixture document: a canvas plus raw content operators.
#[derive(Debug, Clone)]
pub struct PageSpec {
    /// Page width in points.
    pub width: f64,
    /// Page height in points.
    pub height: f64,
    /// Content-stream operators drawn on the page.
    pub ops: String,
}

impl Default for PageSpec {
    fn default() -> Self {
        Self::new()
    }
}

impl PageSpec {
    /// A blank letter page.
    pub fn new() -> Self {
        Self {
            width: 612.0,
            height: 792.0,
            ops: String::new(),
        }
    }

    /// A blank page of an explicit size.
    pub fn sized(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            ..Self::new()
        }
    }

    /// Fill a rectangle with an RGB color (`re f`).
    pub fn fill_rect(mut self, x: f64, y: f64, width: f64, height: f64, rgb: [u8; 3]) -> Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} rg {x} {y} {width} {height} re f",
            f64::from(rgb[0]) / 255.0,
            f64::from(rgb[1]) / 255.0,
            f64::from(rgb[2]) / 255.0
        );
        self
    }

    /// Draw one line of Courier text with its baseline at `(x, y)`.
    pub fn text(mut self, x: f64, y: f64, text: &str) -> Self {
        let _ = writeln!(
            self.ops,
            "BT /F1 24 Tf {x} {y} Td ({}) Tj ET",
            escape_content_text(text)
        );
        self
    }

    /// Draw the fixture image `/Im1` scaled into a rectangle.
    pub fn image(mut self, x: f64, y: f64, width: f64, height: f64) -> Self {
        let _ = writeln!(self.ops, "q {width} 0 0 {height} {x} {y} cm /Im1 Do Q");
        self
    }
}

/// Whole-document fixture options.
#[derive(Debug, Clone)]
pub struct DocSpec {
    /// Pages in order.
    pub pages: Vec<PageSpec>,
    /// 2x2 RGB pixels for `/Im1` (12 bytes) when the document draws images.
    pub image_pixels: Option<Vec<u8>>,
}

impl Default for DocSpec {
    fn default() -> Self {
        Self {
            pages: vec![PageSpec::new()],
            image_pixels: None,
        }
    }
}

impl DocSpec {
    /// A document with the given pages.
    pub fn with_pages(pages: Vec<PageSpec>) -> Self {
        Self {
            pages,
            ..Self::default()
        }
    }

    /// Set the 2x2 fixture image pixels (12 RGB bytes).
    pub fn with_image_pixels(mut self, pixels: Vec<u8>) -> Self {
        self.image_pixels = Some(pixels);
        self
    }
}

/// Assemble a fixture document from a spec.
pub fn build_document(spec: &DocSpec) -> TestResult<Document> {
    let mut doc = Document::with_version("1.7");
    let font_id = doc.add_object(dict(&[
        ("Type", name_obj("Font")),
        ("Subtype", name_obj("Type1")),
        ("BaseFont", name_obj("Courier")),
    ]));
    let mut resources_entries: Vec<(&str, Object)> =
        vec![("Font", dict(&[("F1", Object::Reference(font_id))]).into())];
    if let Some(pixels) = &spec.image_pixels {
        let image_id = doc.add_object(Object::Stream(Stream::new(
            dict(&[
                ("Type", name_obj("XObject")),
                ("Subtype", name_obj("Image")),
                ("Width", Object::Integer(2)),
                ("Height", Object::Integer(2)),
                ("ColorSpace", name_obj("DeviceRGB")),
                ("BitsPerComponent", Object::Integer(8)),
            ]),
            pixels.clone(),
        )));
        resources_entries.push((
            "XObject",
            dict(&[("Im1", Object::Reference(image_id))]).into(),
        ));
    }
    let resources_id = doc.add_object(Object::Dictionary(dict(&resources_entries)));

    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    let mut page_ids = Vec::new();
    for page in &spec.pages {
        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            page.ops.clone().into_bytes(),
        )));
        let page_id = doc.new_object_id();
        doc.objects.insert(page_id, Object::Null);
        page_ids.push(page_id);
        doc.objects.insert(
            page_id,
            Object::Dictionary(dict(&[
                ("Type", name_obj("Page")),
                ("Parent", Object::Reference(pages_id)),
                ("Contents", Object::Reference(content_id)),
                (
                    "MediaBox",
                    arr(vec![
                        Object::Integer(0),
                        Object::Integer(0),
                        num(page.width),
                        num(page.height),
                    ]),
                ),
            ])),
        );
    }

    let kids: Vec<Object> = page_ids.iter().map(|id| Object::Reference(*id)).collect();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name_obj("Pages")),
            ("Kids", arr(kids)),
            (
                "Count",
                Object::Integer(i64::try_from(page_ids.len()).unwrap_or(i64::MAX)),
            ),
            ("Resources", Object::Reference(resources_id)),
        ])),
    );
    let catalog_id = doc.add_object(dict(&[
        ("Type", name_obj("Catalog")),
        ("Pages", Object::Reference(pages_id)),
    ]));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.trailer.set(
        "ID",
        arr(vec![str_obj("fixture-id-001"), str_obj("fixture-id-001")]),
    );
    Ok(doc)
}

/// Serialise a fixture document.
pub fn doc_bytes(doc: &mut Document) -> TestResult<Vec<u8>> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

/// Build and serialise a fixture in one step.
pub fn build_bytes(spec: &DocSpec) -> TestResult<Vec<u8>> {
    let mut doc = build_document(spec)?;
    doc_bytes(&mut doc)
}

/// Encrypt a fixture with the standard handler (RC4 128-bit, V2/R3).
pub fn encrypt_bytes(
    doc: &mut Document,
    owner_password: &str,
    user_password: &str,
) -> TestResult<Vec<u8>> {
    let version = lopdf::EncryptionVersion::V2 {
        document: doc,
        owner_password,
        user_password,
        key_length: 128,
        permissions: lopdf::Permissions::all(),
    };
    let state = lopdf::EncryptionState::try_from(version)?;
    doc.encrypt(&state)?;
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

/// Write `bytes` as `name` inside `dir`.
pub fn write_in(dir: &Path, name: &str, bytes: &[u8]) -> TestResult<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Build and write a fixture as `name` inside `dir`.
pub fn write_fixture(dir: &Path, name: &str, spec: &DocSpec) -> TestResult<PathBuf> {
    let bytes = build_bytes(spec)?;
    write_in(dir, name, &bytes)
}
