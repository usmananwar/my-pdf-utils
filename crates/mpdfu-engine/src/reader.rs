//! Additive read-only helpers for document readers.
//!
//! Readers need two things the inspection model does not expose: the text
//! of a page as positioned lines (to search with options such as
//! case-insensitive or whole-word matching) and the targets of link
//! annotations (to navigate internally, to another local document, or to
//! an external address).
//!
//! Both helpers are read-only and best effort on simple content streams,
//! matching the limits already documented for text search and markup
//! anchoring: text is decoded from content-stream strings, so fonts with
//! custom encodings or `ToUnicode` maps may not produce searchable text.
//! Link targets are resolved through the document catalog for common
//! destination forms; exotic actions are reported as unsupported instead
//! of being guessed.

use std::collections::BTreeMap;

use lopdf::{Dictionary, Object, ObjectId};
use mpdfu_runtime::Result;

use crate::Document;
use crate::document::{
    annot_dicts, box_from_array, dict_name, resolve, resolved_array_owned, text_value,
};
use crate::model::PageBox;

/// One line of text found on a page, in page coordinates.
///
/// `x`/`y` are the line origin (bottom-left of the baseline start) and
/// `font_size` is the size in points active when the line started.
/// `width` is the estimated advance of `text` at that size, using the
/// engine's standard-font metrics, so readers can position highlights
/// without re-measuring.
#[derive(Debug, Clone, PartialEq)]
pub struct PageTextLine {
    /// Decoded line text.
    pub text: String,
    /// Left coordinate of the line start.
    pub x: f64,
    /// Baseline y coordinate of the line start.
    pub y: f64,
    /// Font size in points.
    pub font_size: f64,
    /// Estimated line width in points.
    pub width: f64,
}

/// Where a link annotation points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// An external address (`/URI` action), stored verbatim.
    Uri(String),
    /// A page of this document (1-based).
    InternalPage(u32),
    /// A local file named by a remote-go-to action, with an optional
    /// 1-based page in that file.
    RemoteFile {
        /// File specification text.
        file: String,
        /// 1-based page, when the destination carried one.
        page: Option<u32>,
    },
    /// A recognised action this reader cannot navigate.
    Unsupported(String),
}

/// One link annotation on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLink {
    /// Annotation rectangle in page coordinates, when well formed.
    pub rect: Option<PageBox>,
    /// Resolved target.
    pub target: LinkTarget,
}

impl Document {
    /// Positioned text lines of one page (1-based).
    ///
    /// # Errors
    /// Usage error when the page is out of range; the page content is
    /// treated as empty when it cannot be read, mirroring inspection.
    pub fn page_text_lines(&self, page_number: u32) -> Result<Vec<PageTextLine>> {
        self.require_in_range(&[page_number], "text lines")?;
        let Some(page_id) = self.inner.get_pages().get(&page_number).copied() else {
            return Ok(Vec::new());
        };
        let Ok(content) = self.inner.get_page_content(page_id) else {
            return Ok(Vec::new());
        };
        Ok(crate::content_ops::text_lines(&content)
            .into_iter()
            .map(|(text, x, y, font_size)| PageTextLine {
                width: crate::content_ops::estimated_text_width(
                    &text,
                    font_size,
                    crate::content_ops::StandardFont::Helvetica,
                ),
                text,
                x,
                y,
                font_size,
            })
            .collect())
    }

    /// Link annotations of one page (1-based) with resolved targets.
    ///
    /// # Errors
    /// Usage error when the page is out of range.
    pub fn page_links(&self, page_number: u32) -> Result<Vec<PageLink>> {
        self.require_in_range(&[page_number], "links")?;
        let pages = self.inner.get_pages();
        let Some(page_id) = pages.get(&page_number).copied() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for dict in annot_dicts(&self.inner, page_id) {
            if dict_name(&self.inner, dict, b"Subtype").as_deref() != Some("Link") {
                continue;
            }
            let rect = dict
                .get(b"Rect")
                .ok()
                .and_then(|raw| box_from_array(&self.inner, raw));
            let target = self.link_target(dict, &pages);
            out.push(PageLink { rect, target });
        }
        Ok(out)
    }

    fn link_target(&self, dict: &Dictionary, pages: &BTreeMap<u32, ObjectId>) -> LinkTarget {
        if let Ok(action) = dict.get(b"A") {
            if let Some(action) = resolve(&self.inner, action) {
                return self.action_target(action, pages);
            }
        }
        if let Ok(dest) = dict.get(b"Dest") {
            return match destination_page(&self.inner, pages, dest) {
                Some(page) => LinkTarget::InternalPage(page),
                None => LinkTarget::Unsupported("destination does not resolve to a page".into()),
            };
        }
        LinkTarget::Unsupported("link has no action or destination".into())
    }

    fn action_target(&self, action: &Object, pages: &BTreeMap<u32, ObjectId>) -> LinkTarget {
        let Some(dict) = action.as_dict().ok() else {
            return LinkTarget::Unsupported("action is not a dictionary".into());
        };
        match dict_name(&self.inner, dict, b"S").as_deref() {
            Some("URI") => dict
                .get(b"URI")
                .ok()
                .and_then(|raw| text_value(&self.inner, raw))
                .map_or_else(
                    || LinkTarget::Unsupported("URI action without an address".into()),
                    LinkTarget::Uri,
                ),
            Some("GoTo") => match dict.get(b"D").ok() {
                Some(dest) => match destination_page(&self.inner, pages, dest) {
                    Some(page) => LinkTarget::InternalPage(page),
                    None => {
                        LinkTarget::Unsupported("destination does not resolve to a page".into())
                    }
                },
                None => LinkTarget::Unsupported("go-to action without a destination".into()),
            },
            Some("GoToR") => {
                let file = dict
                    .get(b"F")
                    .ok()
                    .and_then(|raw| file_spec_text(&self.inner, raw));
                let page = dict
                    .get(b"D")
                    .ok()
                    .and_then(|dest| destination_page(&self.inner, pages, dest));
                match file {
                    Some(file) => LinkTarget::RemoteFile { file, page },
                    None => LinkTarget::Unsupported("remote link without a file name".into()),
                }
            }
            Some("Launch") => LinkTarget::Unsupported("launch action".into()),
            Some(other) => LinkTarget::Unsupported(format!("action {other}")),
            None => LinkTarget::Unsupported("action without a type".into()),
        }
    }
}

/// Text of a file specification (string or dictionary with `/UF`/`/F`).
fn file_spec_text(doc: &lopdf::Document, object: &Object) -> Option<String> {
    let resolved = resolve(doc, object)?;
    if let Some(text) = text_value(doc, resolved) {
        return Some(text);
    }
    let dict = resolved.as_dict().ok()?;
    for key in [b"UF".as_slice(), b"F".as_slice(), b"DOS".as_slice()] {
        if let Ok(value) = dict.get(key) {
            if let Some(text) = text_value(doc, value) {
                return Some(text);
            }
        }
    }
    None
}

/// Resolve a destination object to a 1-based page number of this document.
fn destination_page(
    doc: &lopdf::Document,
    pages: &BTreeMap<u32, ObjectId>,
    dest: &Object,
) -> Option<u32> {
    let resolved = resolve(doc, dest)?;
    match resolved {
        Object::Array(items) => items
            .first()
            .and_then(|first| page_number_of(doc, pages, first)),
        Object::Name(name) => named_destination(doc, pages, &String::from_utf8_lossy(name)),
        Object::String(bytes, _) => named_destination(doc, pages, &String::from_utf8_lossy(bytes)),
        Object::Dictionary(_) => {
            let dict = resolved.as_dict().ok()?;
            dict.get(b"D")
                .ok()
                .and_then(|inner| destination_page(doc, pages, inner))
        }
        _ => None,
    }
}

/// Page reference or number from a destination array's first element.
fn page_number_of(
    doc: &lopdf::Document,
    pages: &BTreeMap<u32, ObjectId>,
    object: &Object,
) -> Option<u32> {
    if let Object::Reference(id) = object {
        return pages
            .iter()
            .find(|(_, page_id)| *page_id == id)
            .map(|(number, _)| *number);
    }
    let resolved = resolve(doc, object)?;
    match resolved {
        Object::Integer(index) => {
            // Remote destinations use 0-based page indices.
            let index = u32::try_from(*index).ok()?;
            Some(index.saturating_add(1))
        }
        _ => None,
    }
}

/// Look a named destination up in the catalog `/Dests` or the `/Names`
/// name tree.
fn named_destination(
    doc: &lopdf::Document,
    pages: &BTreeMap<u32, ObjectId>,
    name: &str,
) -> Option<u32> {
    let catalog = doc.catalog().ok()?;
    if let Ok(dests) = catalog.get(b"Dests") {
        if let Some(dict) = resolve(doc, dests).and_then(|object| object.as_dict().ok()) {
            if let Ok(entry) = dict.get(name.as_bytes()) {
                return destination_page(doc, pages, entry);
            }
        }
    }
    if let Ok(names) = catalog.get(b"Names") {
        let names = resolve(doc, names)?.as_dict().ok()?;
        if let Ok(dests) = names.get(b"Dests") {
            let tree = resolve(doc, dests)?.as_dict().ok()?;
            return name_tree_lookup(doc, pages, tree, name.as_bytes(), 0);
        }
    }
    None
}

/// Recursive name-tree lookup, depth-capped for hostile trees.
fn name_tree_lookup(
    doc: &lopdf::Document,
    pages: &BTreeMap<u32, ObjectId>,
    node: &Dictionary,
    name: &[u8],
    depth: usize,
) -> Option<u32> {
    if depth > 16 {
        return None;
    }
    if let Ok(names) = node.get(b"Names") {
        let names = resolved_array_owned(doc, names)?;
        let mut index = 0;
        while index + 1 < names.len() {
            let key = resolve(doc, &names[index]);
            if key.is_some_and(|key| key.as_str().is_ok_and(|text| text == name)) {
                return destination_page(doc, pages, &names[index + 1]);
            }
            index += 2;
        }
    }
    if let Ok(kids) = node.get(b"Kids") {
        let kids = resolved_array_owned(doc, kids)?;
        for kid in kids {
            if let Some(child) = resolve(doc, &kid).and_then(|object| object.as_dict().ok()) {
                if let Some(page) = name_tree_lookup(doc, pages, child, name, depth + 1) {
                    return Some(page);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::LinkTarget;
    use crate::test_support::text_pdf;
    use crate::{Document, LinkAnnotation, PageBox, content_ops};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn text_lines_report_positioned_text() -> TestResult<()> {
        let doc = Document::open_from_bytes(&text_pdf(1, "Hello reader"), None)?;
        let lines = doc.page_text_lines(1)?;
        let line = lines
            .iter()
            .find(|line| line.text.contains("Hello reader"))
            .ok_or("expected the fixture text as one line")?;
        assert!((line.font_size - 12.0).abs() < f64::EPSILON);
        assert!((line.x - 50.0).abs() < f64::EPSILON);
        assert!((line.y - 700.0).abs() < f64::EPSILON);
        assert!(line.width > 0.0);
        Ok(())
    }

    #[test]
    fn text_lines_split_on_line_moves() {
        let content = b"BT /F1 10 Tf 10 700 Td (first) Tj 0 -14 Td (second) Tj ET";
        let lines = content_ops::text_lines(content);
        let texts: Vec<&str> = lines.iter().map(|(text, ..)| text.as_str()).collect();
        assert_eq!(texts, vec!["first", "second"]);
        assert!((lines[1].2 - 686.0).abs() < f64::EPSILON);
    }

    #[test]
    fn uri_links_resolve() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&text_pdf(1, "link"), None)?;
        doc.add_link_annotation(&LinkAnnotation::new(
            1,
            PageBox {
                x1: 10.0,
                y1: 10.0,
                x2: 100.0,
                y2: 30.0,
            },
            "https://example.invalid/reference",
        ))?;
        let links = doc.page_links(1)?;
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.invalid/reference".to_owned())
        );
        assert!(links[0].rect.is_some());
        Ok(())
    }

    #[test]
    fn internal_destination_resolves_to_page() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&text_pdf(2, "pages"), None)?;
        let pages = doc.inner.get_pages();
        let first = *pages.get(&1).ok_or("page 1")?;
        let second = *pages.get(&2).ok_or("page 2")?;
        let annotation = lopdf::Dictionary::from_iter([
            ("Type", lopdf::Object::Name(b"Annot".to_vec())),
            ("Subtype", lopdf::Object::Name(b"Link".to_vec())),
            (
                "Rect",
                lopdf::Object::Array(vec![10.into(), 10.into(), 50.into(), 50.into()]),
            ),
            (
                "Dest",
                lopdf::Object::Array(vec![
                    lopdf::Object::Reference(second),
                    lopdf::Object::Name(b"Fit".to_vec()),
                ]),
            ),
        ]);
        let page = doc.inner.get_dictionary_mut(first)?;
        page.set("Annots", vec![lopdf::Object::Dictionary(annotation)]);
        let links = doc.page_links(1)?;
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, LinkTarget::InternalPage(2));
        Ok(())
    }

    #[test]
    fn remote_file_links_resolve() -> TestResult<()> {
        let mut doc = Document::open_from_bytes(&text_pdf(1, "remote"), None)?;
        let pages = doc.inner.get_pages();
        let page_id = *pages.get(&1).ok_or("page 1")?;
        let action = lopdf::Dictionary::from_iter([
            ("S", lopdf::Object::Name(b"GoToR".to_vec())),
            ("F", lopdf::Object::string_literal("other.pdf")),
            ("D", lopdf::Object::Array(vec![lopdf::Object::Integer(4)])),
        ]);
        let annotation = lopdf::Dictionary::from_iter([
            ("Type", lopdf::Object::Name(b"Annot".to_vec())),
            ("Subtype", lopdf::Object::Name(b"Link".to_vec())),
            ("A", lopdf::Object::Dictionary(action)),
        ]);
        let page = doc.inner.get_dictionary_mut(page_id)?;
        page.set("Annots", vec![lopdf::Object::Dictionary(annotation)]);
        let links = doc.page_links(1)?;
        assert_eq!(
            links[0].target,
            LinkTarget::RemoteFile {
                file: "other.pdf".to_owned(),
                page: Some(5),
            }
        );
        Ok(())
    }

    #[test]
    fn out_of_range_page_is_a_usage_error() -> TestResult<()> {
        let doc = Document::open_from_bytes(&text_pdf(1, "text"), None)?;
        assert!(doc.page_text_lines(9).is_err());
        assert!(doc.page_links(9).is_err());
        Ok(())
    }
}
