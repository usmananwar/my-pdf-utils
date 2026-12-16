//! Fixture builder shared by the engine acceptance tests.
//!
//! Everything here generates small, original PDFs with `lopdf` at test
//! time: no third-party files and no binary fixtures are committed.
//! Encrypted fixtures are produced with the parser library's standard
//! security-handler writer (see [`encrypt_bytes`]); an independent
//! pure-Python generator for one RC4 handler lives in
//! `tools/fixtures/generate_fixtures.py`.
//!
//! Test helpers avoid `unwrap`/`expect` (workspace lints deny them):
//! failures surface as `Box<dyn Error>` through the `?` operator.

#![allow(missing_docs)]
#![allow(
    dead_code,
    reason = "each test crate uses only its own subset of helpers"
)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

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

/// Escape text for a PDF literal string in a content stream.
pub fn escape_content_text(text: &str) -> String {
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

/// One page of a fixture document.
#[derive(Debug, Clone)]
pub struct PageSpec {
    /// Text drawn on the page (may be empty for a rect-only page).
    pub text: String,
    /// Page width in points.
    pub width: f64,
    /// Page height in points.
    pub height: f64,
    /// `/Rotate` value in degrees.
    pub rotation: i32,
    /// Optional `/CropBox` `[x1 y1 x2 y2]`.
    pub crop_box: Option<[f64; 4]>,
    /// Whether to draw a small RGB test image with `/Im1 Do`.
    pub image: bool,
    /// Raw content-stream operators prepended to the page content.
    pub prefix_ops: String,
}

impl PageSpec {
    /// A letter page carrying `text`.
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            width: 612.0,
            height: 792.0,
            rotation: 0,
            crop_box: None,
            image: false,
            prefix_ops: String::new(),
        }
    }

    /// Override the page size.
    pub fn sized(mut self, width: f64, height: f64) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    /// Override the rotation.
    pub fn rotated(mut self, rotation: i32) -> Self {
        self.rotation = rotation;
        self
    }

    /// Add a crop box.
    pub fn cropped(mut self, crop_box: [f64; 4]) -> Self {
        self.crop_box = Some(crop_box);
        self
    }

    /// Draw the test image on the page.
    pub fn with_image(mut self) -> Self {
        self.image = true;
        self
    }
}

/// Whole-document fixture options.
#[derive(Debug, Clone)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "fixture feature toggles are independent switches"
)]
pub struct DocSpec {
    /// PDF version written in the header.
    pub version: String,
    /// Document title.
    pub title: String,
    /// Pages in order.
    pub pages: Vec<PageSpec>,
    /// Outline entries `(title, level, 1-based page number)`.
    pub outlines: Vec<(String, u32, u32)>,
    /// Add a text and a link annotation to every page.
    pub annotations: bool,
    /// Add a text form field with a widget on the first page.
    pub form: bool,
    /// Add an embedded text file attachment.
    pub attachment: bool,
    /// Mark the catalog as tagged.
    pub tagged: bool,
    /// Add a signature dictionary reachable from the catalog.
    pub signature: bool,
}

impl Default for DocSpec {
    fn default() -> Self {
        Self {
            version: "1.7".to_owned(),
            title: "Fixture Document".to_owned(),
            pages: vec![PageSpec::new("Hello from the fixture builder")],
            outlines: Vec::new(),
            annotations: false,
            form: false,
            attachment: false,
            tagged: false,
            signature: false,
        }
    }
}

struct OutlineNode {
    title: String,
    page_id: ObjectId,
    children: Vec<OutlineNode>,
}

fn parse_outline_level(
    entries: &[(String, u32, ObjectId)],
    index: &mut usize,
    level: u32,
) -> Vec<OutlineNode> {
    let mut nodes = Vec::new();
    while *index < entries.len() && entries[*index].1 == level {
        let (title, _, page_id) = &entries[*index];
        *index += 1;
        let children = parse_outline_level(entries, index, level + 1);
        nodes.push(OutlineNode {
            title: title.clone(),
            page_id: *page_id,
            children,
        });
    }
    nodes
}

fn build_outline_level(
    doc: &mut Document,
    nodes: &[OutlineNode],
    parent_id: ObjectId,
) -> (Option<ObjectId>, Option<ObjectId>, usize) {
    if nodes.is_empty() {
        return (None, None, 0);
    }
    let mut sibling_ids = Vec::with_capacity(nodes.len());
    for _ in nodes {
        let id = doc.new_object_id();
        doc.objects.insert(id, Object::Null);
        sibling_ids.push(id);
    }
    let mut total = 0usize;
    for (position, node) in nodes.iter().enumerate() {
        let own_id = sibling_ids[position];
        let (first, last, descendants) = build_outline_level(doc, &node.children, own_id);
        total += 1 + descendants;
        let mut item = dict(&[
            ("Title", lopdf::text_string(&node.title)),
            ("Parent", Object::Reference(parent_id)),
            (
                "Dest",
                arr(vec![Object::Reference(node.page_id), name_obj("Fit")]),
            ),
            (
                "Count",
                Object::Integer(i64::try_from(descendants).unwrap_or(i64::MAX)),
            ),
        ]);
        if let (Some(first_id), Some(last_id)) = (first, last) {
            item.set("First", Object::Reference(first_id));
            item.set("Last", Object::Reference(last_id));
        }
        if position > 0 {
            item.set("Prev", Object::Reference(sibling_ids[position - 1]));
        }
        if position + 1 < sibling_ids.len() {
            item.set("Next", Object::Reference(sibling_ids[position + 1]));
        }
        doc.objects.insert(own_id, Object::Dictionary(item));
    }
    (
        sibling_ids.first().copied(),
        sibling_ids.last().copied(),
        total,
    )
}

fn build_outlines(
    doc: &mut Document,
    spec_outlines: &[(String, u32, u32)],
    page_ids: &[ObjectId],
) -> ObjectId {
    // Normalise/narrow to entries pointing at real pages.
    let mut normalized: Vec<(String, u32, ObjectId)> = Vec::new();
    let mut previous_level: u32 = 0;
    for (title, level, page_number) in spec_outlines {
        let Ok(index) = usize::try_from(page_number.saturating_sub(1)) else {
            continue;
        };
        let Some(page_id) = page_ids.get(index).copied() else {
            continue;
        };
        let level = (*level).clamp(1, previous_level + 1);
        previous_level = level;
        normalized.push((title.clone(), level, page_id));
    }
    let outlines_id = doc.new_object_id();
    doc.objects.insert(outlines_id, Object::Null);
    let mut index = 0usize;
    let forest = parse_outline_level(&normalized, &mut index, 1);
    let (first, last, total) = build_outline_level(doc, &forest, outlines_id);
    let mut root = dict(&[
        ("Type", name_obj("Outlines")),
        (
            "Count",
            Object::Integer(i64::try_from(total).unwrap_or(i64::MAX)),
        ),
    ]);
    if let (Some(first_id), Some(last_id)) = (first, last) {
        root.set("First", Object::Reference(first_id));
        root.set("Last", Object::Reference(last_id));
    }
    doc.objects.insert(outlines_id, Object::Dictionary(root));
    outlines_id
}

/// Assemble a fixture document from a spec.
#[allow(
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "linear fixture assembly with pages_id/page_id neighbouring locals"
)]
pub fn build_document(spec: &DocSpec) -> TestResult<Document> {
    let mut doc = Document::with_version(spec.version.clone());

    let info_id = doc.add_object(dict(&[
        ("Title", str_obj(&spec.title)),
        ("Author", str_obj("Fixture Author")),
        ("Subject", str_obj("Fixture subject")),
        ("Keywords", str_obj("fixture, pdf, engine")),
        ("Creator", str_obj("mpdfu-engine test fixtures")),
        ("Producer", str_obj("mpdfu-engine test fixtures")),
        ("CreationDate", str_obj("D:20260101000000Z")),
        ("ModDate", str_obj("D:20260101000000Z")),
        ("Trapped", name_obj("False")),
        ("CustomKey", str_obj("custom-value")),
    ]));

    let font_id = doc.add_object(dict(&[
        ("Type", name_obj("Font")),
        ("Subtype", name_obj("Type1")),
        ("BaseFont", name_obj("Courier")),
    ]));

    let needs_image = spec.pages.iter().any(|page| page.image);
    let image_id = if needs_image {
        let pixels: Vec<u8> = vec![
            255, 0, 0, 0, 255, 0, //
            0, 0, 255, 255, 255, 0,
        ];
        Some(doc.add_object(Object::Stream(Stream::new(
            dict(&[
                ("Type", name_obj("XObject")),
                ("Subtype", name_obj("Image")),
                ("Width", Object::Integer(2)),
                ("Height", Object::Integer(2)),
                ("ColorSpace", name_obj("DeviceRGB")),
                ("BitsPerComponent", Object::Integer(8)),
            ]),
            pixels,
        ))))
    } else {
        None
    };

    let mut resources_entries: Vec<(&str, Object)> =
        vec![("Font", dict(&[("F1", Object::Reference(font_id))]).into())];
    if let Some(image_id) = image_id {
        resources_entries.push((
            "XObject",
            dict(&[("Im1", Object::Reference(image_id))]).into(),
        ));
    }
    let resources_id = doc.add_object(Object::Dictionary(dict(&resources_entries)));

    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    let mut page_ids: Vec<ObjectId> = Vec::new();

    for page in &spec.pages {
        let mut ops = String::new();
        if !page.prefix_ops.is_empty() {
            ops.push_str(&page.prefix_ops);
            ops.push('\n');
        }
        if page.image {
            ops.push_str("q 200 0 0 200 100 500 cm /Im1 Do Q\n");
        }
        ops.push_str("0 0 1 rg 100 100 200 80 re f\n0 g\n");
        if !page.text.is_empty() {
            let _ = writeln!(
                ops,
                "BT /F1 24 Tf 100 700 Td ({}) Tj ET",
                escape_content_text(&page.text)
            );
        }
        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            ops.into_bytes(),
        )));
        let page_id = doc.new_object_id();
        doc.objects.insert(page_id, Object::Null);
        page_ids.push(page_id);

        let mut page_dict = dict(&[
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
        ]);
        if page.rotation != 0 {
            page_dict.set("Rotate", Object::Integer(i64::from(page.rotation)));
        }
        if let Some(crop) = page.crop_box {
            page_dict.set(
                "CropBox",
                arr(vec![num(crop[0]), num(crop[1]), num(crop[2]), num(crop[3])]),
            );
        }
        if spec.annotations {
            let text_annot = doc.add_object(dict(&[
                ("Type", name_obj("Annot")),
                ("Subtype", name_obj("Text")),
                (
                    "Rect",
                    arr(vec![
                        Object::Integer(100),
                        Object::Integer(600),
                        Object::Integer(120),
                        Object::Integer(620),
                    ]),
                ),
                ("Contents", str_obj("note text")),
                ("T", str_obj("Note")),
                ("Open", Object::Boolean(true)),
                ("P", Object::Reference(page_id)),
            ]));
            let link_annot = doc.add_object(dict(&[
                ("Type", name_obj("Annot")),
                ("Subtype", name_obj("Link")),
                (
                    "Rect",
                    arr(vec![
                        Object::Integer(100),
                        Object::Integer(650),
                        Object::Integer(300),
                        Object::Integer(670),
                    ]),
                ),
                ("Border", arr(vec![Object::Integer(0); 3])),
                (
                    "Dest",
                    arr(vec![Object::Reference(page_id), name_obj("Fit")]),
                ),
                ("P", Object::Reference(page_id)),
            ]));
            page_dict.set(
                "Annots",
                arr(vec![
                    Object::Reference(text_annot),
                    Object::Reference(link_annot),
                ]),
            );
        }
        doc.objects.insert(page_id, Object::Dictionary(page_dict));
    }

    let kids: Vec<Object> = page_ids.iter().map(|id| Object::Reference(*id)).collect();
    let pages_dict = dict(&[
        ("Type", name_obj("Pages")),
        ("Kids", arr(kids)),
        (
            "Count",
            Object::Integer(i64::try_from(page_ids.len()).unwrap_or(i64::MAX)),
        ),
        ("Resources", Object::Reference(resources_id)),
        (
            "MediaBox",
            arr(vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(612),
                Object::Integer(792),
            ]),
        ),
    ]);
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let mut catalog_entries: Vec<(&str, Object)> = vec![
        ("Type", name_obj("Catalog")),
        ("Pages", Object::Reference(pages_id)),
    ];

    if spec.form {
        if let Some(first_page) = page_ids.first().copied() {
            let widget_id = doc.new_object_id();
            doc.objects.insert(widget_id, Object::Null);
            let field_id = doc.add_object(dict(&[
                ("FT", name_obj("Tx")),
                ("T", str_obj("name")),
                ("V", str_obj("Ada Lovelace")),
                ("DA", str_obj("/F1 12 Tf 0 g")),
                ("Kids", arr(vec![Object::Reference(widget_id)])),
            ]));
            let widget = dict(&[
                ("Type", name_obj("Annot")),
                ("Subtype", name_obj("Widget")),
                (
                    "Rect",
                    arr(vec![
                        Object::Integer(100),
                        Object::Integer(500),
                        Object::Integer(320),
                        Object::Integer(524),
                    ]),
                ),
                ("Parent", Object::Reference(field_id)),
                ("P", Object::Reference(first_page)),
                ("F", Object::Integer(4)),
            ]);
            doc.objects.insert(widget_id, Object::Dictionary(widget));
            // Attach the widget to the first page's annotations.
            let page_obj = match doc.get_object_mut(first_page) {
                Ok(obj) => obj,
                Err(err) => return Err(Box::new(err)),
            };
            if let Ok(page_dict) = page_obj.as_dict_mut() {
                match page_dict.get_mut(b"Annots") {
                    Ok(Object::Array(items)) => items.push(Object::Reference(widget_id)),
                    _ => {
                        page_dict.set("Annots", arr(vec![Object::Reference(widget_id)]));
                    }
                }
            }
            let acroform_id = doc.add_object(dict(&[
                ("Fields", arr(vec![Object::Reference(field_id)])),
                ("DA", str_obj("/F1 12 Tf 0 g")),
            ]));
            catalog_entries.push(("AcroForm", Object::Reference(acroform_id)));
        }
    }

    if spec.attachment {
        let attachment_body = b"attachment-body\n".to_vec();
        let body_len = Object::Integer(i64::try_from(attachment_body.len()).unwrap_or(i64::MAX));
        let ef_stream = doc.add_object(Object::Stream(Stream::new(
            dict(&[(
                "Params",
                dict(&[
                    ("Size", body_len),
                    ("ModDate", str_obj("D:20260101000000Z")),
                    ("Subtype", Object::Name(b"text#2Fplain".to_vec())),
                ])
                .into(),
            )]),
            attachment_body,
        )));
        let filespec_id = doc.add_object(dict(&[
            ("Type", name_obj("Filespec")),
            ("F", str_obj("data.txt")),
            ("UF", str_obj("data.txt")),
            ("Desc", str_obj("Fixture attachment")),
            ("EF", dict(&[("F", Object::Reference(ef_stream))]).into()),
        ]));
        let names = dict(&[(
            "EmbeddedFiles",
            dict(&[(
                "Names",
                arr(vec![str_obj("data.txt"), Object::Reference(filespec_id)]),
            )])
            .into(),
        )]);
        catalog_entries.push(("Names", Object::Dictionary(names)));
    }

    if spec.tagged {
        catalog_entries.push((
            "MarkInfo",
            dict(&[("Marked", Object::Boolean(true))]).into(),
        ));
        catalog_entries.push((
            "StructTreeRoot",
            dict(&[("Type", name_obj("StructTreeRoot"))]).into(),
        ));
    }

    if spec.signature {
        let sig_id = doc.add_object(dict(&[
            ("Type", name_obj("Sig")),
            ("Filter", name_obj("ExampleSignatureHandler")),
            ("ByteRange", arr(vec![Object::Integer(0); 4])),
            (
                "Contents",
                Object::String(vec![0_u8; 8], lopdf::StringFormat::Hexadecimal),
            ),
        ]));
        catalog_entries.push((
            "Perms",
            dict(&[("DocMDP", Object::Reference(sig_id))]).into(),
        ));
    }

    if !spec.outlines.is_empty() {
        let outlines_id = build_outlines(&mut doc, &spec.outlines, &page_ids);
        catalog_entries.push(("Outlines", Object::Reference(outlines_id)));
    }

    let catalog_id = doc.add_object(Object::Dictionary(dict(&catalog_entries)));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.trailer.set("Info", Object::Reference(info_id));
    doc.trailer.set(
        "ID",
        arr(vec![str_obj("fixture-id-001"), str_obj("fixture-id-001")]),
    );
    Ok(doc)
}

/// Serialise a fixture document, using a classic xref table for
/// versions before 1.5 and compressing streams.
pub fn doc_bytes(doc: &mut Document) -> TestResult<Vec<u8>> {
    if doc.version.as_str() < "1.5" {
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    }
    doc.compress();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

/// Serialise with object/xref streams (modern layout).
pub fn doc_bytes_modern(doc: &mut Document) -> TestResult<Vec<u8>> {
    doc.compress();
    let mut bytes = Vec::new();
    doc.save_modern(&mut bytes)?;
    Ok(bytes)
}

/// Build and serialise a fixture document in one step.
pub fn build_bytes(spec: &DocSpec) -> TestResult<Vec<u8>> {
    let mut doc = build_document(spec)?;
    doc_bytes(&mut doc)
}

/// Encryption handlers the fixtures exercise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptKind {
    /// V1/R2, RC4 with a 40-bit key.
    Rc4Forty,
    /// V2/R3, RC4 with a 128-bit key.
    Rc4_128,
    /// V4/R4, AES-128 CBC crypt filter.
    Aes128,
    /// V5/R6, AES-256 crypt filter.
    Aes256,
}

impl EncryptKind {
    /// `(encryption /V, /R)` pair this handler writes.
    pub fn version_revision(self) -> (i64, i64) {
        match self {
            Self::Rc4Forty => (1, 2),
            Self::Rc4_128 => (2, 3),
            Self::Aes128 => (4, 4),
            Self::Aes256 => (5, 6),
        }
    }
}

/// Encrypt a fixture document with a standard handler and serialise it.
pub fn encrypt_bytes(
    doc: &mut Document,
    kind: EncryptKind,
    owner_password: &str,
    user_password: &str,
) -> TestResult<Vec<u8>> {
    let permissions = lopdf::Permissions::all();
    let version = match kind {
        EncryptKind::Rc4Forty => lopdf::EncryptionVersion::V1 {
            document: doc,
            owner_password,
            user_password,
            permissions,
        },
        EncryptKind::Rc4_128 => lopdf::EncryptionVersion::V2 {
            document: doc,
            owner_password,
            user_password,
            key_length: 128,
            permissions,
        },
        EncryptKind::Aes128 => {
            let filter: std::sync::Arc<dyn CryptFilter> = std::sync::Arc::new(Aes128CryptFilter);
            let filters: BTreeMap<Vec<u8>, std::sync::Arc<dyn CryptFilter>> =
                BTreeMap::from([(b"StdCF".to_vec(), filter)]);
            lopdf::EncryptionVersion::V4 {
                document: doc,
                encrypt_metadata: true,
                crypt_filters: filters,
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password,
                user_password,
                permissions,
            }
        }
        EncryptKind::Aes256 => {
            // Fixed test key: fixtures must be reproducible byte-for-byte
            // apart from handler-internal randomness (IVs/salts).
            let key = [7_u8; 32];
            let filter: std::sync::Arc<dyn CryptFilter> = std::sync::Arc::new(Aes256CryptFilter);
            let filters: BTreeMap<Vec<u8>, std::sync::Arc<dyn CryptFilter>> =
                BTreeMap::from([(b"StdCF".to_vec(), filter)]);
            let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V5 {
                encrypt_metadata: true,
                crypt_filters: filters,
                file_encryption_key: &key,
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password,
                user_password,
                permissions,
            })?;
            doc.encrypt(&state)?;
            return doc_bytes(doc);
        }
    };
    let state = lopdf::EncryptionState::try_from(version)?;
    doc.encrypt(&state)?;
    doc_bytes(doc)
}

/// Append an incremental revision that changes the document title.
pub fn incremental_bytes(original: &[u8], new_title: &str) -> TestResult<Vec<u8>> {
    let doc = Document::load_mem(original)?;
    let info_id = doc.trailer.get(b"Info")?.as_reference()?;
    let Some(mut info) = doc.get_dictionary(info_id).ok().cloned() else {
        return Err("fixture info object missing".into());
    };
    info.set(b"Title", str_obj(new_title));
    let mut incremental = lopdf::IncrementalDocument::create_from(original.to_vec(), doc);
    incremental
        .new_document
        .set_object(info_id, Object::Dictionary(info));
    let mut out = Vec::new();
    incremental.save_to(&mut out)?;
    Ok(out)
}

/// Assemble a raw PDF from object bodies with a correct xref table.
///
/// Used for the linearization-dictionary fixture and for deliberately
/// malformed structures (deep nesting) that the object builder cannot
/// express. `objects` are `(object number, body)` pairs; generation is
/// always 0.
pub fn raw_pdf(objects: &[(u32, String)], root_id: u32, info_id: u32, version: &str) -> Vec<u8> {
    let mut out: Vec<u8> = format!("%PDF-{version}\n%").into_bytes();
    out.extend_from_slice(&[0xe2, 0xe3, 0xcf, 0xd3, b'\n']);
    let mut offsets: BTreeMap<u32, usize> = BTreeMap::new();
    for (number, body) in objects {
        offsets.insert(*number, out.len());
        out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref_start = out.len();
    let size = objects.iter().map(|(n, _)| *n).max().unwrap_or(0) + 1;
    let mut xref = format!("xref\n0 {size}\n0000000000 65535 f \n");
    for number in 1..size {
        let offset = offsets.get(&number).copied().unwrap_or(0);
        let _ = writeln!(xref, "{offset:010} 00000 n ");
    }
    out.extend_from_slice(xref.as_bytes());
    let trailer = format!(
        "trailer\n<< /Size {size} /Root {root_id} 0 R /Info {info_id} 0 R >>\nstartxref\n{xref_start}\n%%EOF\n"
    );
    out.extend_from_slice(trailer.as_bytes());
    out
}

/// A minimal file whose first object is a linearization dictionary,
/// followed (in the same single xref section) by a one-page document.
/// Real linearized producers write an additional first-page xref
/// section; lopdf reads that chain through `/Prev`, and this fixture
/// exercises the dictionary-detection and opening path.
pub fn linearized_bytes() -> Vec<u8> {
    let content = "BT /F1 24 Tf 100 700 Td (Linearized page) Tj ET";
    let objects = vec![
        (
            1_u32,
            "<< /Linearized 1.0 /L 0000000000 /H [900 120] /O 5 /E 900 /N 1 /T 900 >>".to_owned(),
        ),
        (
            2,
            "<< /Title (Linearized Fixture) /Creator (mpdfu-engine test fixtures) >>".to_owned(),
        ),
        (
            3,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_owned(),
        ),
        (
            4,
            "<< /Type /Pages /Kids [6 0 R] /Count 1 /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 3 0 R >> >> >>"
                .to_owned(),
        ),
        (5, "<< /Type /Catalog /Pages 4 0 R >>".to_owned()),
        (
            6,
            "<< /Type /Page /Parent 4 0 R /Contents 7 0 R >>".to_owned(),
        ),
        (
            7,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ),
    ];
    let mut bytes = raw_pdf(&objects, 5, 2, "1.7");
    // Fix /L to the real file length in place (same width, so every
    // xref offset stays valid; editing via a lossy string conversion
    // would expand the binary header comment and shift all offsets).
    let total = bytes.len();
    let digits = format!("{total:010}");
    if let Some(pos) = bytes.windows(13).position(|w| w == b"/L 0000000000") {
        bytes[pos + 3..pos + 13].copy_from_slice(digits.as_bytes());
    }
    bytes
}

/// Write `bytes` under `dir/name`, returning the full path.
pub fn write_in(dir: &Path, name: &str, bytes: &[u8]) -> TestResult<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}
