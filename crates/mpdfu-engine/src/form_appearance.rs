//! Appearance-stream generation and small PDF object helpers for the
//! interactive-form operations.
//!
//! Every generated appearance is a `Form` `XObject` with a Helvetica font
//! resource taken from the form's `/DR` dictionary, so viewers show field
//! values without needing `/NeedAppearances` regeneration. The drawing is
//! deliberately simple (borders, a check mark, a radio dot, plain text):
//! it is legible, deterministic, and easy to verify in tests.

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::Result;

use crate::document::{add_object_checked, catalog_id, number_object};
use crate::model::{FieldAlignment, PageBox};

/// PDF name object with `#XX` escaping for irregular characters.
pub(crate) fn name(text: &str) -> Object {
    Object::Name(pdf_name_bytes(text))
}

/// Raw bytes of a PDF name, escaping characters outside the regular set.
pub(crate) fn pdf_name_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for byte in text.bytes() {
        let regular = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+');
        if regular {
            out.push(byte);
        } else {
            out.extend_from_slice(format!("#{byte:02X}").as_bytes());
        }
    }
    if out.is_empty() {
        out.push(b'-');
    }
    out
}

/// PDF text-string object (literal for plain text, UTF-16 for the rest).
pub(crate) fn text_object(text: &str) -> Object {
    lopdf::text_string(text)
}

/// Shortest stable decimal text for a geometry number.
pub(crate) fn number_text(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.4}")
    }
}

/// `[x1 y1 x2 y2]` array object for a rectangle.
pub(crate) fn rect_object(rect: PageBox) -> Object {
    Object::Array(vec![
        number_object(rect.x1),
        number_object(rect.y1),
        number_object(rect.x2),
        number_object(rect.y2),
    ])
}

/// A normalised rectangle from four numbers, refusing degenerate boxes.
pub(crate) fn checked_rect(x1: f64, y1: f64, x2: f64, y2: f64) -> Option<PageBox> {
    if ![x1, y1, x2, y2].iter().all(|value| value.is_finite()) {
        return None;
    }
    let rect = PageBox {
        x1: x1.min(x2),
        y1: y1.min(y2),
        x2: x1.max(x2),
        y2: y1.max(y2),
    };
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    Some(rect)
}

/// Ensure the catalog has an indirect `/AcroForm` dictionary and return it.
pub(crate) fn ensure_acroform(doc: &mut lopdf::Document) -> Result<ObjectId> {
    let catalog = catalog_id(doc).ok_or_else(|| {
        mpdfu_runtime::MpdfuError::unsupported("the document catalog cannot be read")
    })?;
    let existing = doc
        .get_dictionary(catalog)
        .ok()
        .and_then(|dict| dict.get(b"AcroForm").ok().cloned());
    match existing {
        Some(Object::Reference(id)) => Ok(id),
        Some(Object::Dictionary(form)) => {
            let id = add_object_checked(doc, Object::Dictionary(form))?;
            if let Ok(dict) = doc.get_dictionary_mut(catalog) {
                dict.set(b"AcroForm", Object::Reference(id));
            }
            Ok(id)
        }
        _ => {
            let mut form = Dictionary::new();
            form.set(b"Fields", Object::Array(Vec::new()));
            form.set(b"DA", Object::string_literal("/Helv 0 Tf 0 g"));
            let id = add_object_checked(doc, Object::Dictionary(form))?;
            if let Ok(dict) = doc.get_dictionary_mut(catalog) {
                dict.set(b"AcroForm", Object::Reference(id));
            }
            Ok(id)
        }
    }
}

/// Ensure `parent[key]` is an indirect dictionary and return its id.
fn ensure_sub_dict(doc: &mut lopdf::Document, parent: ObjectId, key: &[u8]) -> Result<ObjectId> {
    let existing = doc
        .get_dictionary(parent)
        .ok()
        .and_then(|dict| dict.get(key).ok().cloned());
    match existing {
        Some(Object::Reference(id)) => Ok(id),
        Some(Object::Dictionary(dict)) => {
            let id = add_object_checked(doc, Object::Dictionary(dict))?;
            if let Ok(parent_dict) = doc.get_dictionary_mut(parent) {
                parent_dict.set(key.to_vec(), Object::Reference(id));
            }
            Ok(id)
        }
        _ => {
            let id = add_object_checked(doc, Object::Dictionary(Dictionary::new()))?;
            if let Ok(parent_dict) = doc.get_dictionary_mut(parent) {
                parent_dict.set(key.to_vec(), Object::Reference(id));
            }
            Ok(id)
        }
    }
}

/// Ensure the form has a `/Helv` font resource and return its object id.
pub(crate) fn ensure_form_font(doc: &mut lopdf::Document, acroform: ObjectId) -> Result<ObjectId> {
    let dr = ensure_sub_dict(doc, acroform, b"DR")?;
    let fonts = ensure_sub_dict(doc, dr, b"Font")?;
    let existing = doc
        .get_dictionary(fonts)
        .ok()
        .and_then(|dict| dict.get(b"Helv").ok().cloned());
    match existing {
        Some(Object::Reference(id)) => Ok(id),
        Some(object) => {
            let id = add_object_checked(doc, object)?;
            if let Ok(dict) = doc.get_dictionary_mut(fonts) {
                dict.set(b"Helv", Object::Reference(id));
            }
            Ok(id)
        }
        None => {
            let mut font = Dictionary::new();
            font.set(b"Type", name("Font"));
            font.set(b"Subtype", name("Type1"));
            font.set(b"BaseFont", name("Helvetica"));
            font.set(b"Encoding", name("WinAnsiEncoding"));
            let id = add_object_checked(doc, Object::Dictionary(font))?;
            if let Ok(dict) = doc.get_dictionary_mut(fonts) {
                dict.set(b"Helv", Object::Reference(id));
            }
            if let Ok(form) = doc.get_dictionary(acroform) {
                if !form.has(b"DA") {
                    if let Ok(form) = doc.get_dictionary_mut(acroform) {
                        form.set(b"DA", Object::string_literal("/Helv 0 Tf 0 g"));
                    }
                }
            }
            Ok(id)
        }
    }
}

/// Create a `Form` `XObject` appearance stream and return its object id.
pub(crate) fn appearance_stream(
    doc: &mut lopdf::Document,
    width: f64,
    height: f64,
    font: Option<ObjectId>,
    content: Vec<u8>,
) -> Result<ObjectId> {
    let mut dict = Dictionary::new();
    dict.set(b"Type", name("XObject"));
    dict.set(b"Subtype", name("Form"));
    dict.set(b"FormType", Object::Integer(1));
    dict.set(
        b"BBox",
        Object::Array(vec![
            Object::Integer(0),
            Object::Integer(0),
            number_object(width.max(1.0)),
            number_object(height.max(1.0)),
        ]),
    );
    if let Some(font) = font {
        let mut fonts = Dictionary::new();
        fonts.set(b"Helv", Object::Reference(font));
        let mut resources = Dictionary::new();
        resources.set(b"Font", Object::Dictionary(fonts));
        dict.set(b"Resources", Object::Dictionary(resources));
    }
    let stream = Stream::new(dict, content);
    add_object_checked(doc, Object::Stream(stream))
}

/// Replace only the `/N` entry of a widget's `/AP` dictionary.
pub(crate) fn set_normal_appearance(
    doc: &mut lopdf::Document,
    widget: ObjectId,
    normal: Object,
) -> Result<()> {
    let existing = doc
        .get_dictionary(widget)
        .ok()
        .and_then(|dict| dict.get(b"AP").ok().cloned());
    let mut appearance = match existing {
        Some(Object::Dictionary(dict)) => dict,
        Some(Object::Reference(id)) => doc.get_dictionary(id).ok().cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    };
    appearance.set(b"N", normal);
    let dict = doc.get_dictionary_mut(widget).map_err(|_| {
        mpdfu_runtime::MpdfuError::unsupported("a widget dictionary cannot be updated")
    })?;
    dict.set(b"AP", Object::Dictionary(appearance));
    Ok(())
}

/// Set a widget's appearance state (`/AS`) from raw name bytes.
pub(crate) fn set_widget_state(
    doc: &mut lopdf::Document,
    widget: ObjectId,
    raw: &[u8],
) -> Result<()> {
    let dict = doc.get_dictionary_mut(widget).map_err(|_| {
        mpdfu_runtime::MpdfuError::unsupported("a widget dictionary cannot be updated")
    })?;
    dict.set(b"AS", Object::Name(raw.to_vec()));
    Ok(())
}

/// A button appearance state: raw name bytes plus decoded text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ButtonState {
    /// Raw name bytes as stored in the appearance dictionary.
    pub raw: Vec<u8>,
    /// Decoded text.
    pub text: String,
}

/// The "on" appearance state of a button widget, if any.
pub(crate) fn widget_on_state(doc: &lopdf::Document, widget: &Dictionary) -> Option<ButtonState> {
    let ap = widget.get(b"AP").ok()?;
    let ap = crate::document::resolved_dict_owned(doc, ap)?;
    let normal = ap.get(b"N").ok()?;
    let normal = crate::document::resolve(doc, normal)?;
    match normal {
        Object::Dictionary(states) => {
            for (key, _) in states {
                if key.as_slice() != b"Off" {
                    return Some(ButtonState {
                        raw: key.clone(),
                        text: crate::document::decode_pdf_name(key),
                    });
                }
            }
            None
        }
        Object::Stream(_) => widget
            .get(b"AS")
            .ok()
            .and_then(|object| object.as_name().ok())
            .filter(|raw| *raw != b"Off")
            .map(|raw| ButtonState {
                raw: raw.to_vec(),
                text: crate::document::decode_pdf_name(raw),
            }),
        _ => None,
    }
}

/// Widget rectangle, when present and well formed.
pub(crate) fn widget_rect(doc: &lopdf::Document, widget: &Dictionary) -> Option<PageBox> {
    let raw = widget.get(b"Rect").ok()?;
    crate::document::box_from_array(doc, raw)
}

/// A `/DA` string split into font size and colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DaStyle {
    /// Font size in points (`0` = automatic).
    pub font_size: f64,
    /// Fill colour.
    pub color: [f64; 3],
}

impl Default for DaStyle {
    fn default() -> Self {
        Self {
            font_size: 0.0,
            color: [0.0, 0.0, 0.0],
        }
    }
}

/// Parse the font size (`Tf`) and fill colour (`g`/`rg`) of a `/DA` text.
pub(crate) fn parse_da(text: Option<&str>) -> DaStyle {
    let Some(text) = text else {
        return DaStyle::default();
    };
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut style = DaStyle::default();
    let mut numbers: Vec<f64> = Vec::new();
    for token in tokens {
        if let Ok(value) = token.parse::<f64>() {
            numbers.push(value);
            continue;
        }
        match token {
            "Tf" => {
                if let Some(size) = numbers.last() {
                    style.font_size = *size;
                }
            }
            "g" => {
                if let Some(gray) = numbers.last() {
                    style.color = [*gray, *gray, *gray];
                }
            }
            "rg" => {
                if numbers.len() >= 3 {
                    let start = numbers.len() - 3;
                    style.color = [numbers[start], numbers[start + 1], numbers[start + 2]];
                }
            }
            _ => {}
        }
        numbers.clear();
    }
    style
}

/// Clamp a colour component into `0.0..=1.0`.
fn clamp01(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Escape text for a PDF literal string in a content stream.
fn escape_literal(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.extend_from_slice(b"\\\\"),
            '(' => out.extend_from_slice(b"\\("),
            ')' => out.extend_from_slice(b"\\)"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\n' => out.extend_from_slice(b"\\n"),
            other => {
                let mut buffer = [0_u8; 4];
                out.extend_from_slice(other.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    out
}

/// A text-showing operand: a literal for ASCII, UTF-16BE hex otherwise.
fn show_text(text: &str) -> Vec<u8> {
    if text.chars().all(|ch| u32::from(ch) < 128) {
        let mut out = vec![b'('];
        out.extend_from_slice(&escape_literal(text));
        out.push(b')');
        out
    } else {
        let mut out = Vec::with_capacity(4 + text.len() * 2);
        out.extend_from_slice(b"<FEFF");
        for unit in text.encode_utf16() {
            out.extend_from_slice(format!("{unit:04X}").as_bytes());
        }
        out.push(b'>');
        out
    }
}

/// Rough Helvetica advance width for layout (0.5 em per character).
fn text_width(text: &str, size: f64) -> f64 {
    let chars = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
    f64::from(chars) * size * 0.5
}

/// Content for a bordered text/choice box.
fn boxed_text_content(
    rect: PageBox,
    lines: &[(String, bool)],
    size: f64,
    color: [f64; 3],
    alignment: FieldAlignment,
) -> Vec<u8> {
    let width = rect.width();
    let height = rect.height();
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "q 1 1 1 rg 0 0 {} {} re f\n",
            number_text(width),
            number_text(height)
        )
        .as_bytes(),
    );
    out.extend_from_slice(
        format!(
            "0.55 G 0.7 w 0.35 0.35 {} {} re S\n",
            number_text((width - 0.7).max(0.1)),
            number_text((height - 0.7).max(0.1))
        )
        .as_bytes(),
    );
    let size = if size > 0.0 { size } else { 12.0 };
    let leading = size * 1.2;
    let padding = 3.0;
    let baseline = (height - size - 2.0).max(2.0);
    out.extend_from_slice(b"BT\n");
    out.extend_from_slice(format!("/Helv {} Tf\n", number_text(size)).as_bytes());
    out.extend_from_slice(
        format!(
            "{} {} {} rg\n",
            number_text(clamp01(color[0])),
            number_text(clamp01(color[1])),
            number_text(clamp01(color[2]))
        )
        .as_bytes(),
    );
    for (index, (line, highlighted)) in lines.iter().enumerate() {
        let y = baseline - f64::from(u32::try_from(index).unwrap_or(0)) * leading;
        if y < -leading {
            break;
        }
        if *highlighted {
            out.extend_from_slice(
                format!(
                    "0.80 0.88 1 rg 1 {} {} {} re f\n{} {} {} rg\n",
                    number_text((y - 2.0).max(0.0)),
                    number_text((width - 2.0).max(0.1)),
                    number_text(size + 2.0),
                    number_text(clamp01(color[0])),
                    number_text(clamp01(color[1])),
                    number_text(clamp01(color[2]))
                )
                .as_bytes(),
            );
        }
        let advance = text_width(line, size);
        let x = match alignment {
            FieldAlignment::Left => padding,
            FieldAlignment::Center => ((width - advance) / 2.0).max(padding),
            FieldAlignment::Right => (width - advance - padding).max(padding),
        };
        out.extend_from_slice(
            format!(
                "1 0 0 1 {} {} Tm\n",
                number_text(x),
                number_text(y.max(2.0))
            )
            .as_bytes(),
        );
        out.extend_from_slice(&show_text(line));
        out.extend_from_slice(b" Tj\n");
    }
    out.extend_from_slice(b"ET\nQ\n");
    out
}

/// Content for a text field.
pub(crate) fn text_content(
    rect: PageBox,
    text: &str,
    size: f64,
    color: [f64; 3],
    alignment: FieldAlignment,
    multiline: bool,
) -> Vec<u8> {
    let lines: Vec<(String, bool)> = if multiline {
        text.split('\n')
            .map(|line| (line.to_owned(), false))
            .collect()
    } else {
        vec![(text.to_owned(), false)]
    };
    boxed_text_content(rect, &lines, size, color, alignment)
}

/// Content for a combo box.
pub(crate) fn combo_content(
    rect: PageBox,
    text: &str,
    size: f64,
    color: [f64; 3],
    alignment: FieldAlignment,
) -> Vec<u8> {
    boxed_text_content(rect, &[(text.to_owned(), false)], size, color, alignment)
}

/// Content for a list box with selected rows highlighted.
pub(crate) fn list_content(
    rect: PageBox,
    options: &[String],
    selected: &[String],
    size: f64,
    color: [f64; 3],
) -> Vec<u8> {
    let lines: Vec<(String, bool)> = options
        .iter()
        .map(|option| (option.clone(), selected.contains(option)))
        .collect();
    let size = if size > 0.0 {
        size
    } else {
        let fit = (rect.height() - 4.0) / 1.2;
        fit.clamp(6.0, 12.0)
    };
    boxed_text_content(rect, &lines, size, color, FieldAlignment::Left)
}

/// Content for a check box (`on` draws the check mark).
pub(crate) fn check_content(rect: PageBox, on: bool) -> Vec<u8> {
    let width = rect.width();
    let height = rect.height();
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "q 1 1 1 rg 0 0 {} {} re f 0 G 1 w 0.5 0.5 {} {} re S\n",
            number_text(width),
            number_text(height),
            number_text((width - 1.0).max(0.1)),
            number_text((height - 1.0).max(0.1))
        )
        .as_bytes(),
    );
    if on {
        out.extend_from_slice(
            format!(
                "0 G 1.6 w 1 J 1 j {} {} m {} {} l {} {} l S\n",
                number_text(width * 0.2),
                number_text(height * 0.55),
                number_text(width * 0.4),
                number_text(height * 0.3),
                number_text(width * 0.78),
                number_text(height * 0.72)
            )
            .as_bytes(),
        );
    }
    out.extend_from_slice(b"Q\n");
    out
}

/// Append one coordinate pair.
fn point(out: &mut Vec<u8>, x: f64, y: f64) {
    out.extend_from_slice(format!("{} {} ", number_text(x), number_text(y)).as_bytes());
}

/// Append a circle path to `out`.
fn circle_path(out: &mut Vec<u8>, center_x: f64, center_y: f64, radius: f64) {
    let k = radius * 0.552_284_8;
    let (cx, cy) = (center_x, center_y);
    point(out, cx - radius, cy);
    out.extend_from_slice(b"m ");
    point(out, cx - radius, cy + k);
    point(out, cx - k, cy + radius);
    point(out, cx, cy + radius);
    out.extend_from_slice(b"c ");
    point(out, cx + k, cy + radius);
    point(out, cx + radius, cy + k);
    point(out, cx + radius, cy);
    out.extend_from_slice(b"c ");
    point(out, cx + radius, cy - k);
    point(out, cx + k, cy - radius);
    point(out, cx, cy - radius);
    out.extend_from_slice(b"c ");
    point(out, cx - k, cy - radius);
    point(out, cx - radius, cy - k);
    point(out, cx - radius, cy);
    out.extend_from_slice(b"c\n");
}

/// Content for a radio-button widget (`on` draws the dot).
pub(crate) fn radio_content(rect: PageBox, on: bool) -> Vec<u8> {
    let width = rect.width();
    let height = rect.height();
    let radius = (width.min(height) / 2.0 - 1.0).max(0.5);
    let center_x = width / 2.0;
    let center_y = height / 2.0;
    let mut out = Vec::new();
    out.extend_from_slice(b"q 1 1 1 rg 0 0 ");
    out.extend_from_slice(
        format!(
            "{} {} re f 0 G 0.8 w ",
            number_text(width),
            number_text(height)
        )
        .as_bytes(),
    );
    circle_path(&mut out, center_x, center_y, radius);
    out.extend_from_slice(b"S\n");
    if on {
        out.extend_from_slice(b"0 G ");
        circle_path(&mut out, center_x, center_y, (radius * 0.55).max(0.5));
        out.extend_from_slice(b"f\n");
    }
    out.extend_from_slice(b"Q\n");
    out
}

/// Content for a push-button widget with a centred caption.
pub(crate) fn push_button_content(rect: PageBox, caption: &str) -> Vec<u8> {
    let width = rect.width();
    let height = rect.height();
    let size = (height * 0.4).clamp(6.0, 14.0);
    let advance = text_width(caption, size);
    let x = ((width - advance) / 2.0).max(2.0);
    let y = ((height - size) / 2.0).max(2.0);
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "q 0.93 0.93 0.93 rg 0 0 {} {} re f 0.3 G 1 w 0.5 0.5 {} {} re S\n",
            number_text(width),
            number_text(height),
            number_text((width - 1.0).max(0.1)),
            number_text((height - 1.0).max(0.1))
        )
        .as_bytes(),
    );
    out.extend_from_slice(b"BT 0 g ");
    out.extend_from_slice(format!("/Helv {} Tf 1 0 0 1 ", number_text(size)).as_bytes());
    out.extend_from_slice(format!("{} {} Tm ", number_text(x), number_text(y)).as_bytes());
    out.extend_from_slice(&show_text(caption));
    out.extend_from_slice(b" Tj ET\nQ\n");
    out
}

/// Content for an unsigned signature-field placeholder.
pub(crate) fn signature_content(rect: PageBox, label: &str) -> Vec<u8> {
    let width = rect.width();
    let height = rect.height();
    let size = (height * 0.3).clamp(6.0, 10.0);
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "q 0.97 0.97 0.97 rg 0 0 {} {} re f 0.4 G 0.7 w 0.35 0.35 {} {} re S\n",
            number_text(width),
            number_text(height),
            number_text((width - 0.7).max(0.1)),
            number_text((height - 0.7).max(0.1))
        )
        .as_bytes(),
    );
    out.extend_from_slice(b"BT 0.4 g ");
    out.extend_from_slice(format!("/Helv {} Tf 1 0 0 1 3 3 Tm ", number_text(size)).as_bytes());
    out.extend_from_slice(&show_text(label));
    out.extend_from_slice(b" Tj ET\nQ\n");
    out
}
