//! Fixture builder for the page-tools tests.
//!
//! Generates small, original PDFs with `lopdf` at test time - no committed
//! binary fixtures and no third-party documents. Pages carry distinct text
//! and optional sizes/rotations, documents can carry outlines, form fields,
//! metadata, and an optional standard-handler password.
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
    clippy::too_many_lines,
    clippy::unnecessary_wraps,
    reason = "linear fixture assembly mirrors the PDF object graph; TestResult keeps the helper composable"
)]

use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

pub type TestResult<T> = Result<T, Box<dyn Error>>;

pub fn dict(entries: &[(&str, Object)]) -> Dictionary {
    let mut dict = Dictionary::new();
    for (key, value) in entries {
        dict.set(*key, value.clone());
    }
    dict
}

pub fn name_obj(text: &str) -> Object {
    Object::Name(text.as_bytes().to_vec())
}

pub fn str_obj(text: &str) -> Object {
    Object::string_literal(text)
}

pub fn arr(items: Vec<Object>) -> Object {
    Object::Array(items)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "fixture geometry uses whole points"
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

/// One page of a fixture document.
#[derive(Debug, Clone)]
pub struct PageSpec {
    pub text: String,
    pub width: f64,
    pub height: f64,
    pub rotation: i32,
}

impl PageSpec {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            width: 612.0,
            height: 792.0,
            rotation: 0,
        }
    }

    pub fn sized(mut self, width: f64, height: f64) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    pub fn rotated(mut self, rotation: i32) -> Self {
        self.rotation = rotation;
        self
    }
}

/// One form field to attach to a page (1-based page number).
#[derive(Debug, Clone)]
pub struct FieldSpec {
    pub name: String,
    pub page: u32,
}

impl FieldSpec {
    pub fn new(name: &str, page: u32) -> Self {
        Self {
            name: name.to_owned(),
            page,
        }
    }
}

/// Whole-document fixture options.
#[derive(Debug, Clone)]
pub struct DocSpec {
    pub title: String,
    pub pages: Vec<PageSpec>,
    /// Outline entries `(title, level, 1-based page number)`.
    pub outlines: Vec<(String, u32, u32)>,
    /// Form fields to attach.
    pub fields: Vec<FieldSpec>,
}

impl Default for DocSpec {
    fn default() -> Self {
        Self {
            title: "Fixture Document".to_owned(),
            pages: vec![PageSpec::new("page one")],
            outlines: Vec::new(),
            fields: Vec::new(),
        }
    }
}

impl DocSpec {
    pub fn with_pages(count: usize) -> Self {
        Self {
            pages: (1..=count)
                .map(|index| PageSpec::new(&format!("page {index}")))
                .collect(),
            ..Self::default()
        }
    }

    pub fn outline(mut self, title: &str, level: u32, page: u32) -> Self {
        self.outlines.push((title.to_owned(), level, page));
        self
    }

    pub fn field(mut self, name: &str, page: u32) -> Self {
        self.fields.push(FieldSpec::new(name, page));
        self
    }

    pub fn titled(mut self, title: &str) -> Self {
        title.clone_into(&mut self.title);
        self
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
pub fn build_document(spec: &DocSpec) -> TestResult<Document> {
    let mut doc = Document::with_version("1.7");

    let info_id = doc.add_object(dict(&[
        ("Title", str_obj(&spec.title)),
        ("Creator", str_obj("mpdfu-pages test fixtures")),
        ("Producer", str_obj("mpdfu-pages test fixtures")),
        ("CreationDate", str_obj("D:20260101000000Z")),
        ("ModDate", str_obj("D:20260101000000Z")),
    ]));

    let font_id = doc.add_object(dict(&[
        ("Type", name_obj("Font")),
        ("Subtype", name_obj("Type1")),
        ("BaseFont", name_obj("Courier")),
    ]));
    let resources_id = doc.add_object(dict(&[(
        "Font",
        dict(&[("F1", Object::Reference(font_id))]).into(),
    )]));

    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    let mut page_ids: Vec<ObjectId> = Vec::new();
    let mut field_entries: Vec<Object> = Vec::new();
    let mut widget_ids: Vec<(ObjectId, u32)> = Vec::new();

    for page in &spec.pages {
        let mut ops = String::new();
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
        doc.objects.insert(page_id, Object::Dictionary(page_dict));
    }

    for field in &spec.fields {
        let Ok(page_index) = usize::try_from(field.page.saturating_sub(1)) else {
            continue;
        };
        let Some(page_id) = page_ids.get(page_index).copied() else {
            continue;
        };
        let widget_id = doc.new_object_id();
        doc.objects.insert(widget_id, Object::Null);
        let field_id = doc.add_object(dict(&[
            ("FT", name_obj("Tx")),
            ("T", str_obj(&field.name)),
            ("V", str_obj("value")),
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
            ("P", Object::Reference(page_id)),
            ("F", Object::Integer(4)),
        ]);
        doc.objects.insert(widget_id, Object::Dictionary(widget));
        widget_ids.push((widget_id, field.page));
        field_entries.push(Object::Reference(field_id));
    }

    // Attach widgets to their pages' annotation arrays.
    for (widget_id, page_number) in &widget_ids {
        let Ok(index) = usize::try_from(page_number.saturating_sub(1)) else {
            continue;
        };
        let Some(page_id) = page_ids.get(index).copied() else {
            continue;
        };
        if let Ok(page_obj) = doc.get_object_mut(page_id) {
            if let Ok(page_dict) = page_obj.as_dict_mut() {
                match page_dict.get_mut(b"Annots") {
                    Ok(Object::Array(items)) => items.push(Object::Reference(*widget_id)),
                    _ => {
                        page_dict.set("Annots", arr(vec![Object::Reference(*widget_id)]));
                    }
                }
            }
        }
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
    ]);
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let mut catalog_entries: Vec<(&str, Object)> = vec![
        ("Type", name_obj("Catalog")),
        ("Pages", Object::Reference(pages_id)),
    ];
    if !field_entries.is_empty() {
        let acroform_id = doc.add_object(dict(&[
            ("Fields", arr(field_entries)),
            ("DA", str_obj("/F1 12 Tf 0 g")),
        ]));
        catalog_entries.push(("AcroForm", Object::Reference(acroform_id)));
    }
    if !spec.outlines.is_empty() {
        let outlines_id = build_outlines(&mut doc, &spec.outlines, &page_ids);
        catalog_entries.push(("Outlines", Object::Reference(outlines_id)));
    }
    let catalog_id = doc.add_object(Object::Dictionary(dict(&catalog_entries)));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.trailer.set("Info", Object::Reference(info_id));
    // The standard security handler needs a file id when encrypting.
    doc.trailer.set(
        "ID",
        arr(vec![str_obj("fixture-id-001"), str_obj("fixture-id-001")]),
    );
    Ok(doc)
}

/// Serialise a fixture document.
pub fn doc_bytes(doc: &mut Document) -> TestResult<Vec<u8>> {
    doc.compress();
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
