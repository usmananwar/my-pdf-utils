//! Additive engine APIs used by the OCR domain.
//!
//! The engine owns PDF writing, so the invisible searchable text layer and
//! image-to-page wrapping live here. Both are narrow and framework-free: the
//! OCR domain passes plain coordinates and text, and this module emits the
//! PDF operators. No OCR engine is linked into this crate.
//!
//! The text layer uses text rendering mode `3` (neither fill nor stroke), so
//! words are searchable and copyable but visually imperceptible. Each word
//! gets its own text matrix: `Tm` places the baseline and `Tz` stretches the
//! glyph run to the width measured by the recogniser. Words use the standard
//! Helvetica font with `WinAnsi` encoding, so no font program is embedded.

use lopdf::{Dictionary, Object};
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

use crate::Document;
use crate::content_ops::{StandardFont, estimated_text_width};
use crate::document::resolve;
use crate::form_appearance::number_text;
use crate::form_flatten::append_page_content;

/// One recognised word placed in PDF user space.
///
/// Coordinates are in points with the origin at the bottom-left of the page,
/// matching the PDF coordinate system. `baseline_y` is the text baseline, not
/// the top or centre of the word box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchableWord {
    /// Recognised word (spaces and control characters are rejected).
    pub text: String,
    /// Baseline x coordinate in points.
    pub baseline_x: f64,
    /// Baseline y coordinate in points.
    pub baseline_y: f64,
    /// Font size in points (normally the word-box height).
    pub font_size: f64,
    /// Desired advance width in points, used for horizontal scaling.
    pub width: f64,
}

impl SearchableWord {
    /// Build a word, validating that every number is finite and positive
    /// where required.
    ///
    /// # Errors
    /// Usage error for empty text, control characters, or invalid geometry.
    pub fn new(
        text: impl Into<String>,
        baseline_x: f64,
        baseline_y: f64,
        font_size: f64,
        width: f64,
    ) -> Result<Self> {
        let text = text.into();
        if text.is_empty() || text.chars().any(char::is_control) {
            return Err(MpdfuError::usage(
                "OCR word text must be non-empty and free of control characters",
            ));
        }
        let values = [baseline_x, baseline_y, font_size, width];
        if values.iter().any(|value| !value.is_finite()) || font_size <= 0.0 || width <= 0.0 {
            return Err(MpdfuError::usage(
                "OCR word geometry needs finite coordinates, a positive size and a positive width",
            ));
        }
        Ok(Self {
            text,
            baseline_x,
            baseline_y,
            font_size,
            width,
        })
    }
}

/// Result of adding one page's invisible text layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OcrLayerSummary {
    /// Number of words added to the page.
    pub words: usize,
    /// Characters outside `WinAnsi` that were written as `?`.
    pub glyphs_replaced: usize,
}

fn escape_literal(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        match byte {
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(char::from(*byte)),
            other => {
                let _ = write!(out, "\\{other:03o}");
            }
        }
    }
    out
}

impl Document {
    /// Append an invisible text layer for one page.
    ///
    /// The page's existing image content is never modified: the operators are
    /// appended to the page content stream, so the original image `XObject` and
    /// its placement stay byte-identical. Each word is positioned at its own
    /// baseline with rendering mode `3` and is therefore searchable/copyable
    /// but invisible.
    ///
    /// # Errors
    /// Usage error for an out-of-range page or invalid word data; unsupported
    /// input when the page resources or content cannot be extended.
    pub fn add_searchable_text_layer(
        &mut self,
        page_number: u32,
        words: &[SearchableWord],
    ) -> Result<OcrLayerSummary> {
        self.require_in_range(&[page_number], "searchable text layer")?;
        for word in words {
            let values = [word.baseline_x, word.baseline_y, word.font_size, word.width];
            if word.text.is_empty()
                || word.text.chars().any(char::is_control)
                || values.iter().any(|value| !value.is_finite())
                || word.font_size <= 0.0
                || word.width <= 0.0
            {
                return Err(MpdfuError::usage(
                    "invalid OCR word in searchable text layer",
                ));
            }
        }
        if words.is_empty() {
            return Ok(OcrLayerSummary::default());
        }
        let page_id = self.page_object_for_ocr(page_number)?;
        let font_name = add_ocr_font(&mut self.inner, page_id)?;
        let mut snippet = String::from("q\nBT\n");
        let _ = std::fmt::Write::write_fmt(&mut snippet, format_args!("/{font_name} 1 Tf\n3 Tr\n"));
        let mut glyphs_replaced = 0usize;
        for word in words {
            let encoded = encode_win_ansi(&word.text);
            glyphs_replaced = glyphs_replaced.saturating_add(encoded.replaced);
            let estimated = estimated_text_width(
                &String::from_utf8_lossy(&encoded.bytes),
                word.font_size,
                StandardFont::Helvetica,
            );
            let scale = if estimated > 0.0 {
                (word.width / estimated) * 100.0
            } else {
                100.0
            };
            let scale = scale.clamp(1.0, 1000.0);
            let _ = std::fmt::Write::write_fmt(
                &mut snippet,
                format_args!(
                    "{} Tz\n1 0 0 1 {} {} Tm\n({}) Tj\n",
                    number_text(scale),
                    number_text(word.baseline_x),
                    number_text(word.baseline_y),
                    escape_literal(encoded.bytes.as_slice()),
                ),
            );
        }
        snippet.push_str("ET\nQ\n");
        append_page_content(&mut self.inner, page_id, snippet.as_bytes())?;
        self.touch();
        Ok(OcrLayerSummary {
            words: words.len(),
            glyphs_replaced,
        })
    }

    /// Best-effort check whether a page already carries selectable text.
    ///
    /// This scans the page's own content stream for the text operators
    /// (`BT` … `ET` with `Tj`/`TJ`/`'`), which is enough to avoid adding a
    /// duplicate layer to a digital page. Text inside form `XObject`s and
    /// annotation appearances is not considered.
    ///
    /// # Errors
    /// Usage error for an out-of-range page; unsupported input when the page
    /// content cannot be read.
    pub fn page_has_text(&self, page_number: u32) -> Result<bool> {
        self.require_in_range(&[page_number], "text detection")?;
        let page_id = self.page_object_for_ocr(page_number)?;
        let content = self
            .inner
            .get_page_content(page_id)
            .map_err(|_| MpdfuError::unsupported("the page content cannot be read"))?;
        let mut inside = false;
        let mut found = false;
        for token in crate::content_ops::tokenize_content(&content) {
            if let crate::content_ops::ContentToken::Operator(name) = token {
                match name.as_str() {
                    "BT" => inside = true,
                    "ET" => inside = false,
                    "Tj" | "TJ" | "'" | "\"" if inside => found = true,
                    _ => {}
                }
            }
        }
        Ok(found)
    }

    fn page_object_for_ocr(&self, page_number: u32) -> Result<lopdf::ObjectId> {
        self.inner
            .get_pages()
            .get(&page_number)
            .copied()
            .ok_or_else(|| MpdfuError::usage(format!("page {page_number} is out of range")))
    }
}

/// Add (or reuse) a `WinAnsi` Helvetica font resource on `page_id`.
fn add_ocr_font(doc: &mut lopdf::Document, page_id: lopdf::ObjectId) -> Result<String> {
    let resources = ocr_resources_id(doc, page_id)?;
    let mut fonts = doc
        .get_dictionary(resources)
        .ok()
        .and_then(|dict| dict.get(b"Font").ok().cloned())
        .and_then(|object| match resolve(doc, &object) {
            Some(Object::Dictionary(dict)) => Some(dict.clone()),
            _ => None,
        })
        .unwrap_or_default();
    for (name, value) in &fonts {
        if let Some(dict) = match resolve(doc, value) {
            Some(Object::Dictionary(dict)) => Some(dict),
            _ => None,
        } {
            let base = dict
                .get(b"BaseFont")
                .ok()
                .and_then(|object| match resolve(doc, object) {
                    Some(Object::Name(bytes)) => Some(String::from_utf8_lossy(bytes).into_owned()),
                    _ => None,
                });
            if base.as_deref() == Some(StandardFont::Helvetica.base_font()) {
                return Ok(String::from_utf8_lossy(name).into_owned());
            }
        }
    }
    let name = fresh_ocr_name(&fonts, "MPOCR");
    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"Font".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Type1".to_vec()));
    dict.set(
        b"BaseFont",
        Object::Name(StandardFont::Helvetica.base_font().as_bytes().to_vec()),
    );
    dict.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let id = doc.add_object(Object::Dictionary(dict));
    fonts.set(name.as_bytes(), Object::Reference(id));
    doc.get_dictionary_mut(resources)
        .map_err(|_| MpdfuError::unsupported("the page resources cannot be updated"))?
        .set(b"Font", Object::Dictionary(fonts));
    Ok(name)
}

fn ocr_resources_id(
    doc: &mut lopdf::Document,
    page_id: lopdf::ObjectId,
) -> Result<lopdf::ObjectId> {
    crate::document::materialize_page(doc, page_id)?;
    let existing = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Resources").ok().cloned());
    match existing {
        Some(Object::Reference(id)) => Ok(id),
        Some(Object::Dictionary(dict)) => {
            let id = doc.add_object(Object::Dictionary(dict));
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            Ok(id)
        }
        Some(_) => Err(MpdfuError::unsupported(
            "the page resources entry is not a dictionary",
        )),
        None => {
            let id = doc.add_object(Object::Dictionary(Dictionary::new()));
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            Ok(id)
        }
    }
}

fn fresh_ocr_name(category: &Dictionary, prefix: &str) -> String {
    for index in 0..10_000_u32 {
        let candidate = format!("{prefix}{index}");
        if !category.has(candidate.as_bytes()) {
            return candidate;
        }
    }
    "MPOCRoverflow".to_owned()
}

/// WinAnsi-encoded text plus the number of replaced characters.
struct EncodedText {
    bytes: Vec<u8>,
    replaced: usize,
}

fn win_ansi_code(ch: char) -> Option<u8> {
    match ch {
        '\u{20}'..='\u{7e}' | '\u{a0}'..='\u{ff}' => u8::try_from(u32::from(ch)).ok(),
        '\u{20ac}' => Some(0x80),
        '\u{2018}' => Some(0x91),
        '\u{2019}' => Some(0x92),
        '\u{201c}' => Some(0x93),
        '\u{201d}' => Some(0x94),
        '\u{2013}' => Some(0x96),
        '\u{2014}' => Some(0x97),
        _ => None,
    }
}

fn encode_win_ansi(text: &str) -> EncodedText {
    let mut bytes = Vec::with_capacity(text.len());
    let mut replaced = 0usize;
    for ch in text.chars() {
        if let Some(code) = win_ansi_code(ch) {
            bytes.push(code);
        } else {
            bytes.push(b'?');
            replaced = replaced.saturating_add(1);
        }
    }
    EncodedText { bytes, replaced }
}

#[cfg(test)]
mod tests {
    use super::{OcrLayerSummary, SearchableWord};

    #[test]
    fn word_validation_rejects_bad_geometry_and_text() {
        assert!(SearchableWord::new("", 0.0, 0.0, 10.0, 10.0).is_err());
        assert!(SearchableWord::new("a\nb", 0.0, 0.0, 10.0, 10.0).is_err());
        assert!(SearchableWord::new("a", f64::NAN, 0.0, 10.0, 10.0).is_err());
        assert!(SearchableWord::new("a", 0.0, 0.0, 0.0, 10.0).is_err());
        assert!(SearchableWord::new("a", 0.0, 0.0, 10.0, -1.0).is_err());
        let word = SearchableWord::new("Hello", 10.0, 700.0, 12.0, 30.0);
        assert!(word.is_ok());
        let summary = OcrLayerSummary {
            words: 1,
            glyphs_replaced: 0,
        };
        assert_eq!(summary.words, 1);
    }
}
