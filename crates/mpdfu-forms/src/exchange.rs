//! Form-data exchange codecs: FDF, XFDF, JSON, and CSV.
//!
//! Every codec round-trips [`FormData`] exactly (values and their order).
//! Malformed input fails with an actionable message naming the format and
//! the problem; nothing is guessed or silently dropped.
//!
//! ### Mapping
//!
//! - Names are fully qualified dot-joined field names, exactly as the
//!   interactive form reports them.
//! - A scalar field has one value; a multi-select field has several.
//! - FDF and XFDF hold one `/V` entry (or `<value>` elements) per field.
//! - JSON is `{"schema": "mpdfu-form-data", "version": 1, "fields":
//!   [{"name": ..., "values": [...]}, ...]}`.
//! - CSV has the header `name,value`, one row per value (repeated name
//!   rows for multi-value fields). A row with only a name means "no
//!   values"; an empty second column means the empty string.

use std::fmt::Write as _;

use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

use crate::model::{DataFormat, FormData};

/// Schema identifier written into JSON exports.
pub const JSON_SCHEMA: &str = "mpdfu-form-data";
/// JSON format version written into exports.
pub const JSON_VERSION: u32 = 1;

fn malformed(format: DataFormat, detail: impl Into<String>) -> MpdfuError {
    MpdfuError::unsupported(format!(
        "the {} form data is malformed: {}",
        format.as_str().to_ascii_uppercase(),
        detail.into()
    ))
}

/// Serialise form data in the requested format.
///
/// # Errors
/// Internal category when a JSON value cannot be serialised (not expected
/// for this plain data model).
pub fn export(data: &FormData, format: DataFormat) -> Result<Vec<u8>> {
    match format {
        DataFormat::Json => export_json(data),
        DataFormat::Csv => Ok(export_csv(data)),
        DataFormat::Fdf => Ok(export_fdf(data)),
        DataFormat::Xfdf => Ok(export_xfdf(data)),
    }
}

/// Parse form data in the requested format.
///
/// # Errors
/// Unsupported-input category with a format-specific message for malformed
/// or non-UTF-8 data.
pub fn import(bytes: &[u8], format: DataFormat) -> Result<FormData> {
    match format {
        DataFormat::Json => import_json(bytes),
        DataFormat::Csv => import_csv(bytes),
        DataFormat::Fdf => import_fdf(bytes),
        DataFormat::Xfdf => import_xfdf(bytes),
    }
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

/// JSON document shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct JsonDocument {
    schema: String,
    version: u32,
    fields: Vec<crate::model::FormDataEntry>,
}

fn export_json(data: &FormData) -> Result<Vec<u8>> {
    let document = JsonDocument {
        schema: JSON_SCHEMA.to_owned(),
        version: JSON_VERSION,
        fields: data.entries.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&document)
        .map_err(|err| MpdfuError::internal(format!("could not serialise form data: {err}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn import_json(bytes: &[u8]) -> Result<FormData> {
    let document: JsonDocument = serde_json::from_slice(bytes)
        .map_err(|err| malformed(DataFormat::Json, format!("invalid JSON: {err}")))?;
    if document.schema != JSON_SCHEMA {
        return Err(malformed(
            DataFormat::Json,
            format!("expected schema '{JSON_SCHEMA}', got '{}'", document.schema),
        ));
    }
    if document.version != JSON_VERSION {
        return Err(malformed(
            DataFormat::Json,
            format!(
                "unsupported version {} (expected {JSON_VERSION})",
                document.version
            ),
        ));
    }
    let mut data = FormData::new();
    for entry in document.fields {
        if entry.name.trim().is_empty() {
            return Err(malformed(DataFormat::Json, "a field has an empty name"));
        }
        data.push(entry.name, entry.values);
    }
    Ok(data)
}

// ---------------------------------------------------------------------------
// CSV (RFC 4180)
// ---------------------------------------------------------------------------

fn csv_escape(text: &str) -> String {
    if text.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

fn export_csv(data: &FormData) -> Vec<u8> {
    let mut out = String::from("name,value\r\n");
    for entry in &data.entries {
        if entry.values.is_empty() {
            out.push_str(&csv_escape(&entry.name));
            out.push_str("\r\n");
        }
        for value in &entry.values {
            out.push_str(&csv_escape(&entry.name));
            out.push(',');
            out.push_str(&csv_escape(value));
            out.push_str("\r\n");
        }
    }
    out.into_bytes()
}

/// Parse CSV bytes into records.
fn csv_records(text: &str) -> Result<Vec<Vec<String>>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    let mut field_started = false;
    while let Some(ch) = chars.next() {
        if quoted {
            match ch {
                '"' => {
                    if chars.peek() == Some(&'"') {
                        let _ = chars.next();
                        field.push('"');
                    } else {
                        quoted = false;
                    }
                }
                other => field.push(other),
            }
            continue;
        }
        match ch {
            '"' if !field_started => {
                quoted = true;
                field_started = true;
            }
            ',' => {
                record.push(std::mem::take(&mut field));
                field_started = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                field_started = false;
            }
            '\n' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                field_started = false;
            }
            other => {
                field.push(other);
                field_started = true;
            }
        }
    }
    if quoted {
        return Err(malformed(DataFormat::Csv, "a quoted value is not closed"));
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    Ok(records)
}

fn import_csv(bytes: &[u8]) -> Result<FormData> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| malformed(DataFormat::Csv, "the file is not UTF-8 text"))?;
    let records = csv_records(text)?;
    let mut iter = records.into_iter().filter(|record| !record.is_empty());
    let header = iter
        .next()
        .ok_or_else(|| malformed(DataFormat::Csv, "the file is empty"))?;
    let header: Vec<String> = header
        .iter()
        .map(|column| column.trim().to_ascii_lowercase())
        .collect();
    if header.first().map(String::as_str) != Some("name") {
        return Err(malformed(
            DataFormat::Csv,
            "the header must start with 'name' (expected 'name,value')",
        ));
    }
    let value_index = header
        .iter()
        .position(|column| column == "value")
        .ok_or_else(|| malformed(DataFormat::Csv, "the header must contain 'value'"))?;
    let mut data = FormData::new();
    for (number, record) in iter.enumerate() {
        let name = record.first().cloned().unwrap_or_default();
        if name.is_empty() {
            return Err(malformed(
                DataFormat::Csv,
                format!("row {} has an empty field name", number + 2),
            ));
        }
        let values = match record.get(value_index) {
            Some(value) => vec![value.clone()],
            None => Vec::new(),
        };
        data.push(name, values);
    }
    Ok(data.merged())
}

// ---------------------------------------------------------------------------
// FDF (PDF-syntax form data)
// ---------------------------------------------------------------------------

fn write_literal(out: &mut Vec<u8>, text: &str) {
    if !text.is_ascii() {
        out.push(b'<');
        out.extend_from_slice(b"FEFF");
        for unit in text.encode_utf16() {
            out.extend_from_slice(format!("{unit:04X}").as_bytes());
        }
        out.push(b'>');
        return;
    }
    out.push(b'(');
    for byte in text.bytes() {
        match byte {
            b'(' | b')' | b'\\' => {
                out.push(b'\\');
                out.push(byte);
            }
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\n' => out.extend_from_slice(b"\\n"),
            other => out.push(other),
        }
    }
    out.push(b')');
}

fn export_fdf(data: &FormData) -> Vec<u8> {
    let mut out: Vec<u8> = b"%FDF-1.2\n%\xE2\xE3\xCF\xD3\n1 0 obj\n<< /FDF << /Fields [".to_vec();
    for entry in &data.entries {
        out.extend_from_slice(b"<< /T ");
        write_literal(&mut out, &entry.name);
        out.extend_from_slice(b" /V ");
        match entry.values.as_slice() {
            [one] => write_literal(&mut out, one),
            many => {
                out.push(b'[');
                for value in many {
                    write_literal(&mut out, value);
                    out.push(b' ');
                }
                out.push(b']');
            }
        }
        out.extend_from_slice(b" >> ");
    }
    out.extend_from_slice(b"] >> >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n");
    out
}

/// Minimal PDF-syntax value used by the FDF reader.
#[derive(Debug, Clone, PartialEq)]
enum FdfValue {
    Name(Vec<u8>),
    Text(Vec<u8>),
    Array(Vec<Self>),
    Dict(Vec<(Vec<u8>, Self)>),
    Other,
}

impl FdfValue {
    fn as_text(&self) -> Option<String> {
        match self {
            Self::Text(bytes) | Self::Name(bytes) => Some(decode_pdf_text(bytes)),
            _ => None,
        }
    }

    fn as_values(&self) -> Vec<String> {
        match self {
            Self::Array(items) => items.iter().filter_map(Self::as_text).collect(),
            other => other.as_text().into_iter().collect(),
        }
    }
}

/// Decode a PDF text string (with BOM detection) or name bytes.
fn decode_pdf_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) || bytes.starts_with(&[0xFF, 0xFE]) {
        let object = lopdf::Object::String(bytes.to_vec(), lopdf::StringFormat::Hexadecimal);
        return lopdf::decode_text_string(&object)
            .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned());
    }
    // Plain ASCII (including control characters such as line breaks) is
    // already the text; UTF-8 covers values written by this tool. Only
    // fall back to PDFDocEncoding when the bytes are neither.
    if bytes.is_ascii() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let object = lopdf::Object::String(bytes.to_vec(), lopdf::StringFormat::Literal);
    lopdf::decode_text_string(&object)
        .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}

/// Tokenizer for the subset of PDF syntax FDF files use.
struct FdfTokens<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> FdfTokens<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, index: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(byte) = self.bytes.get(self.index) {
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' => self.index += 1,
                b'%' => {
                    while let Some(byte) = self.bytes.get(self.index) {
                        self.index += 1;
                        if *byte == b'\n' || *byte == b'\r' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    #[allow(clippy::too_many_lines, reason = "one match arm per PDF lexical token")]
    fn next(&mut self) -> Option<Token> {
        self.skip_ws();
        let byte = *self.bytes.get(self.index)?;
        match byte {
            b'<' if self.bytes.get(self.index + 1) == Some(&b'<') => {
                self.index += 2;
                Some(Token::DictStart)
            }
            b'>' if self.bytes.get(self.index + 1) == Some(&b'>') => {
                self.index += 2;
                Some(Token::DictEnd)
            }
            b'[' => {
                self.index += 1;
                Some(Token::ArrayStart)
            }
            b']' => {
                self.index += 1;
                Some(Token::ArrayEnd)
            }
            b'/' => {
                self.index += 1;
                let start = self.index;
                while let Some(byte) = self.bytes.get(self.index) {
                    if matches!(
                        byte,
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b'['
                            | b']'
                            | b'<'
                            | b'>'
                            | b'('
                            | b')'
                            | b'/'
                    ) {
                        break;
                    }
                    self.index += 1;
                }
                Some(Token::Name(self.bytes[start..self.index].to_vec()))
            }
            b'(' => {
                self.index += 1;
                let mut out = Vec::new();
                let mut depth = 1_usize;
                while let Some(byte) = self.bytes.get(self.index) {
                    self.index += 1;
                    match byte {
                        b'\\' => {
                            if let Some(escaped) = self.bytes.get(self.index) {
                                self.index += 1;
                                match escaped {
                                    b'n' => out.push(b'\n'),
                                    b'r' => out.push(b'\r'),
                                    b't' => out.push(b'\t'),
                                    b'b' => out.push(0x08),
                                    b'f' => out.push(0x0c),
                                    b'(' | b')' | b'\\' => out.push(*escaped),
                                    b'\r' => {
                                        if self.bytes.get(self.index) == Some(&b'\n') {
                                            self.index += 1;
                                        }
                                    }
                                    b'\n' => {}
                                    other => out.push(*other),
                                }
                            }
                        }
                        b'(' => {
                            depth += 1;
                            out.push(b'(');
                        }
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                            out.push(b')');
                        }
                        other => out.push(*other),
                    }
                }
                Some(Token::Text(out))
            }
            b'<' => {
                self.index += 1;
                let start = self.index;
                while let Some(byte) = self.bytes.get(self.index) {
                    if *byte == b'>' {
                        break;
                    }
                    self.index += 1;
                }
                let hex: Vec<u8> = self.bytes[start..self.index]
                    .iter()
                    .filter(|byte| byte.is_ascii_hexdigit())
                    .copied()
                    .collect();
                self.index += 1;
                let text: String = String::from_utf8_lossy(&hex).into_owned();
                let mut out = Vec::new();
                let mut chars = text.chars();
                while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
                    let value = u8::from_str_radix(&format!("{hi}{lo}"), 16).unwrap_or(0);
                    out.push(value);
                }
                Some(Token::Text(out))
            }
            _ => {
                let start = self.index;
                while let Some(byte) = self.bytes.get(self.index) {
                    if matches!(
                        byte,
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b'['
                            | b']'
                            | b'<'
                            | b'>'
                            | b'('
                            | b')'
                            | b'/'
                    ) {
                        break;
                    }
                    self.index += 1;
                }
                let word = &self.bytes[start..self.index];
                Some(Token::Word(String::from_utf8_lossy(word).into_owned()))
            }
        }
    }
}

/// One lexical token.
#[derive(Debug, Clone, PartialEq)]
enum Token {
    DictStart,
    DictEnd,
    ArrayStart,
    ArrayEnd,
    Name(Vec<u8>),
    Text(Vec<u8>),
    Word(String),
}

fn parse_fdf_value(tokens: &mut FdfTokens<'_>, token: Token) -> FdfValue {
    match token {
        Token::DictStart => {
            let mut entries = Vec::new();
            let mut pending_key: Option<Vec<u8>> = None;
            while let Some(next) = tokens.next() {
                match next {
                    Token::DictEnd => break,
                    Token::Name(name) => pending_key = Some(name),
                    other => {
                        let value = parse_fdf_value(tokens, other);
                        match pending_key.take() {
                            Some(key) => entries.push((key, value)),
                            None => entries.push((Vec::new(), value)),
                        }
                    }
                }
            }
            FdfValue::Dict(entries)
        }
        Token::ArrayStart => {
            let mut items = Vec::new();
            while let Some(next) = tokens.next() {
                if next == Token::ArrayEnd {
                    break;
                }
                items.push(parse_fdf_value(tokens, next));
            }
            FdfValue::Array(items)
        }
        Token::Name(name) => FdfValue::Name(name),
        Token::Text(text) => FdfValue::Text(text),
        Token::Word(_) | Token::DictEnd | Token::ArrayEnd => FdfValue::Other,
    }
}

/// Walk a value tree collecting `(name, values)` pairs from field dictionaries.
fn collect_fdf_fields(value: &FdfValue, prefix: &str, out: &mut Vec<(String, Vec<String>)>) {
    if let FdfValue::Dict(entries) = value {
        let own = entries
            .iter()
            .find(|(key, _)| key.as_slice() == b"T")
            .and_then(|(_, value)| value.as_text());
        let full = match (prefix.is_empty(), own) {
            (true, Some(name)) => name,
            (false, Some(name)) => format!("{prefix}.{name}"),
            (false, None) => prefix.to_owned(),
            (true, None) => String::new(),
        };
        if let Some((_, value)) = entries.iter().find(|(key, _)| key.as_slice() == b"V") {
            if !full.is_empty() {
                out.push((full.clone(), value.as_values()));
            }
        }
        // FDF may nest fields through /Kids instead of dot-joined names.
        if let Some(kids) = entries
            .iter()
            .find(|(key, _)| key.as_slice() == b"Kids")
            .map(|(_, value)| value)
        {
            collect_fdf_fields(kids, &full, out);
        } else {
            for (_, child) in entries {
                if matches!(child, FdfValue::Dict(_) | FdfValue::Array(_)) {
                    collect_fdf_fields(child, &full, out);
                }
            }
        }
    } else if let FdfValue::Array(items) = value {
        for item in items {
            collect_fdf_fields(item, prefix, out);
        }
    }
}

fn import_fdf(bytes: &[u8]) -> Result<FormData> {
    if !bytes.windows(4).any(|window| window == b"%FDF") {
        return Err(malformed(DataFormat::Fdf, "missing the %FDF header"));
    }
    let mut tokens = FdfTokens::new(bytes);
    let mut roots: Vec<FdfValue> = Vec::new();
    while let Some(token) = tokens.next() {
        roots.push(parse_fdf_value(&mut tokens, token));
    }
    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();
    for root in &roots {
        collect_fdf_fields(root, "", &mut pairs);
    }
    if pairs.is_empty() {
        return Err(malformed(
            DataFormat::Fdf,
            "no /Fields entries with names and values were found",
        ));
    }
    let mut data = FormData::new();
    for (name, values) in pairs {
        data.push(name, values);
    }
    Ok(data.merged())
}

// ---------------------------------------------------------------------------
// XFDF (XML)
// ---------------------------------------------------------------------------

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn export_xfdf(data: &FormData) -> Vec<u8> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xfdf>\n  <fields>\n",
    );
    for entry in &data.entries {
        let _ = writeln!(out, "    <field name=\"{}\">", xml_escape(&entry.name));
        for value in &entry.values {
            let _ = writeln!(out, "      <value>{}</value>", xml_escape(value));
        }
        out.push_str("    </field>\n");
    }
    out.push_str("  </fields>\n</xfdf>\n");
    out.into_bytes()
}

/// Flush the current XFDF field element into `data`.
fn xfdf_flush_field(prefixes: &mut Vec<String>, values: &mut Vec<String>, data: &mut FormData) {
    let field_name = prefixes.join(".");
    let _ = prefixes.pop();
    if field_name.is_empty() {
        values.clear();
    } else {
        data.push(field_name, std::mem::take(values));
    }
}

/// Handle one XFDF start/empty element.
fn xfdf_start_element(
    element: &quick_xml::events::BytesStart<'_>,
    empty: bool,
    prefixes: &mut Vec<String>,
    values: &mut Vec<String>,
    in_value: &mut bool,
    value_text: &mut String,
    data: &mut FormData,
) -> Result<()> {
    let name = String::from_utf8_lossy(element.name().as_ref()).into_owned();
    if name == "field" {
        let mut field_name = None;
        for attribute in element.attributes().flatten() {
            if attribute.key.as_ref() == b"name" {
                field_name = attribute
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .ok()
                    .map(std::borrow::Cow::into_owned);
            }
        }
        let field_name = field_name.ok_or_else(|| {
            malformed(DataFormat::Xfdf, "a <field> element has no name attribute")
        })?;
        prefixes.push(field_name);
        values.clear();
        if empty {
            xfdf_flush_field(prefixes, values, data);
        }
    } else if name == "value" {
        if empty {
            values.push(String::new());
        } else {
            *in_value = true;
            value_text.clear();
        }
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "one event loop handles start, text, and end tags"
)]
fn import_xfdf(bytes: &[u8]) -> Result<FormData> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| malformed(DataFormat::Xfdf, "the file is not UTF-8 text"))?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut prefixes: Vec<String> = Vec::new();
    let mut values: Vec<String> = Vec::new();
    let mut in_value = false;
    let mut value_text = String::new();
    let mut data = FormData::new();

    loop {
        let event = reader
            .read_event()
            .map_err(|err| malformed(DataFormat::Xfdf, format!("invalid XML: {err}")))?;
        match event {
            quick_xml::events::Event::Start(element) => xfdf_start_element(
                &element,
                false,
                &mut prefixes,
                &mut values,
                &mut in_value,
                &mut value_text,
                &mut data,
            )?,
            quick_xml::events::Event::Empty(element) => xfdf_start_element(
                &element,
                true,
                &mut prefixes,
                &mut values,
                &mut in_value,
                &mut value_text,
                &mut data,
            )?,
            quick_xml::events::Event::Text(text) => {
                if in_value {
                    let decoded = text
                        .decode()
                        .map_err(|err| malformed(DataFormat::Xfdf, err.to_string()))?;
                    let unescaped = quick_xml::escape::unescape(&decoded)
                        .map_err(|err| malformed(DataFormat::Xfdf, err.to_string()))?;
                    value_text.push_str(&unescaped);
                }
            }
            quick_xml::events::Event::End(element) => {
                let name = String::from_utf8_lossy(element.name().as_ref()).into_owned();
                if name == "value" {
                    in_value = false;
                    values.push(std::mem::take(&mut value_text));
                } else if name == "field" {
                    xfdf_flush_field(&mut prefixes, &mut values, &mut data);
                }
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
    }
    if !prefixes.is_empty() {
        return Err(malformed(
            DataFormat::Xfdf,
            "a <field> element is not closed",
        ));
    }
    Ok(data.merged())
}

#[cfg(test)]
mod tests {
    use super::{export, import};
    use crate::model::{DataFormat, FormData};

    fn sample() -> FormData {
        let mut data = FormData::new();
        data.push("person.name", vec!["Ada Lovelace".to_owned()]);
        data.push("agree", vec!["Yes".to_owned()]);
        data.push(
            "tags",
            vec!["alpha".to_owned(), "beta, with comma".to_owned()],
        );
        data.push("empty_text", vec![String::new()]);
        data.push("no_values", Vec::new());
        data.push("quoted \"name\"", vec!["line one\nline two".to_owned()]);
        data
    }

    #[test]
    fn every_format_round_trips_identically() {
        for format in DataFormat::ALL {
            let bytes = export(&sample(), format).unwrap_or_default();
            assert!(!bytes.is_empty(), "empty export for {format:?}");
            let imported = import(&bytes, format).unwrap_or_default();
            assert_eq!(imported, sample(), "round trip failed for {format:?}");
        }
    }

    #[test]
    fn malformed_inputs_fail_with_actionable_messages() {
        let cases: Vec<(DataFormat, &[u8])> = vec![
            (DataFormat::Json, b"not json"),
            (
                DataFormat::Json,
                b"{\"schema\":\"other\",\"version\":1,\"fields\":[]}",
            ),
            (
                DataFormat::Json,
                b"{\"schema\":\"mpdfu-form-data\",\"version\":9,\"fields\":[]}",
            ),
            (DataFormat::Csv, b"wrong,header\nx,y\n"),
            (DataFormat::Csv, b"name,value\n\"unclosed\n"),
            (DataFormat::Fdf, b"not an fdf"),
            (DataFormat::Xfdf, b"<xfdf><fields><field></fields></xfdf>"),
            (DataFormat::Xfdf, b"\xff\xfe"),
        ];
        for (format, bytes) in cases {
            let result = import(bytes, format);
            assert!(result.is_err(), "{format:?} accepted malformed input");
            if let Err(err) = result {
                assert_eq!(err.exit_code(), 5, "{format:?}: {err}");
                assert!(err.to_string().contains("malformed"), "{err}");
            }
        }
    }

    #[test]
    fn csv_has_the_documented_header_and_repeated_rows() {
        let mut data = FormData::new();
        data.push("multi", vec!["a".to_owned(), "b".to_owned()]);
        let text = String::from_utf8(export(&data, DataFormat::Csv).unwrap_or_default())
            .unwrap_or_default();
        assert!(text.starts_with("name,value\r\n"));
        assert_eq!(text.matches("multi,").count(), 2);
    }

    #[test]
    fn xfdf_nested_fields_join_into_fully_qualified_names() {
        let xml = b"<?xml version=\"1.0\"?><xfdf>
            <fields><field name=\"person\"><field name=\"name\"><value>Ada</value></field></field></fields></xfdf>";
        let data = import(xml, DataFormat::Xfdf).unwrap_or_default();
        assert_eq!(data.get("person.name"), Some(&["Ada".to_owned()][..]));
    }
}
