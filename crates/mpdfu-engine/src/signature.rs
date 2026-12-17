//! PDF signature dictionaries, incremental signing templates, and clearing.
//!
//! Signing is split between the engine and the security domain: the
//! security domain owns certificates and the CMS container, while this
//! module owns every byte of PDF structure around it.
//!
//! [`Document::prepare_signature`] appends one incremental update that
//! carries a signature field, its widget annotation (with an appearance
//! stream for visible signatures), and a signature dictionary whose
//! `/Contents` is a zero-filled hex placeholder with room for the CMS
//! payload. The returned [`PreparedSignature`] exposes the exact
//! `/ByteRange` and the covered bytes; [`PreparedSignature::embed_cms`]
//! writes the finished CMS value back into the placeholder without
//! changing a single byte offset, so the ranges stay valid and earlier
//! revisions (including earlier signatures) are preserved verbatim.
//!
//! Verification needs the original file bytes plus the parsed structure:
//! [`Document::signature_entries`] lists every signature dictionary with
//! its byte range, raw contents, metadata, and field/widget context, and
//! [`Document::signed_data`] returns the concatenated covered bytes for
//! digest and CMS checks. This module never interprets the CMS payload.
//!
//! [`Document::clear_signatures`] removes selected (or all) signature
//! fields, widgets, and dictionaries from the in-memory document and
//! prunes what became unreachable; saving the result produces a clean
//! file with no signature objects.

use std::collections::HashSet;
use std::fmt::Write as _;

use lopdf::{Dictionary, IncrementalDocument, Object, ObjectId, Stream, StringFormat};
use mpdfu_runtime::{MpdfuError, Result};

use crate::content_ops::PdfImage;
use crate::document::{
    Document, add_object_checked, catalog_id, resolve, resolved_array_owned, text_value,
};
use crate::form_field::collect_fields;
use crate::model::{AcroFieldKind, PageBox};

/// Zero-filled space reserved for the CMS payload in `/Contents`
/// (16 KiB of DER, written as 32 KiB of hex digits). A signature with
/// a certificate chain far larger than this fails with a clear error.
pub const SIGNATURE_CONTENTS_CAPACITY: usize = 16 * 1024;

/// Fixed-width placeholder written for the `/ByteRange` integers. The
/// actual values are patched in place after serialisation, so they must
/// never grow beyond ten digits (files are capped far below 10 GiB).
const BYTE_RANGE_PLACEHOLDER: i64 = 1_000_000_000;

/// Largest integer an `f64` can hold exactly (2^53); PDF offsets are far
/// smaller, so integral reals below it convert without rounding.
const EXACT_INTEGER_LIMIT: f64 = 9_007_199_254_740_992.0;

/// Text lines and optional image drawn into a visible signature widget.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SignatureAppearance {
    /// Text lines, top to bottom. Characters outside the `WinAnsi`
    /// repertoire are drawn as `?`.
    pub lines: Vec<String>,
    /// Optional image drawn above the text.
    pub image: Option<PdfImage>,
}

impl SignatureAppearance {
    /// Appearance with only text lines.
    #[must_use]
    pub fn text(lines: Vec<String>) -> Self {
        Self { lines, image: None }
    }

    /// Whether the appearance has anything to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| line.trim().is_empty()) && self.image.is_none()
    }
}

/// One signing request: where the signature goes and what it records.
#[derive(Debug, Clone)]
pub struct SignatureSpec {
    /// Existing unsigned signature field to sign. When `None`, a new
    /// field named `SignatureN` is created.
    pub field_name: Option<String>,
    /// 1-based page carrying the widget.
    pub page: u32,
    /// Visible widget rectangle. `None` creates an invisible signature
    /// (zero rectangle, no appearance stream).
    pub rect: Option<PageBox>,
    /// Appearance drawn for visible signatures.
    pub appearance: SignatureAppearance,
    /// `/Name` entry (signer display name).
    pub signer_name: Option<String>,
    /// `/Reason` entry.
    pub reason: Option<String>,
    /// `/Location` entry.
    pub location: Option<String>,
    /// `/M` entry as a PDF date string. `None` omits it.
    pub signing_time: Option<String>,
    /// DER bytes reserved for the CMS payload.
    pub capacity: usize,
}

impl SignatureSpec {
    /// An invisible signature on page 1 with the default capacity.
    #[must_use]
    pub fn invisible(page: u32) -> Self {
        Self {
            field_name: None,
            page,
            rect: None,
            appearance: SignatureAppearance::default(),
            signer_name: None,
            reason: None,
            location: None,
            signing_time: None,
            capacity: SIGNATURE_CONTENTS_CAPACITY,
        }
    }

    /// A visible signature filling `rect`.
    #[must_use]
    pub fn visible(page: u32, rect: PageBox) -> Self {
        Self {
            rect: Some(rect),
            ..Self::invisible(page)
        }
    }
}

/// A serialised signature update waiting for its CMS payload.
#[derive(Debug, Clone)]
pub struct PreparedSignature {
    bytes: Vec<u8>,
    byte_range: [u64; 4],
    contents_offset: usize,
    contents_hex_len: usize,
    field_name: String,
}

impl PreparedSignature {
    /// The PDF image with the placeholder and the final `/ByteRange`.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The four `/ByteRange` integers (offset, length, offset, length).
    #[must_use]
    pub fn byte_range(&self) -> [u64; 4] {
        self.byte_range
    }

    /// Name of the signature field this update signs.
    #[must_use]
    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    /// The exact bytes a CMS signature must cover (the two ranges).
    #[must_use]
    pub fn signed_data(&self) -> Vec<u8> {
        let [first, first_len, second, second_len] = self.byte_range;
        let first = usize::try_from(first).unwrap_or(0);
        let first_len = usize::try_from(first_len).unwrap_or(0);
        let second = usize::try_from(second).unwrap_or(0);
        let second_len = usize::try_from(second_len).unwrap_or(0);
        let mut out = Vec::with_capacity(first_len + second_len);
        out.extend_from_slice(&self.bytes[first..first + first_len]);
        out.extend_from_slice(&self.bytes[second..second + second_len]);
        out
    }

    /// Write the DER-encoded CMS payload into `/Contents` and return the
    /// finished PDF image. Remaining placeholder digits stay `0`, which
    /// CMS parsers ignore as trailing padding.
    ///
    /// # Errors
    /// Usage category when the payload does not fit the reserved space.
    pub fn embed_cms(&self, cms_der: &[u8]) -> Result<Vec<u8>> {
        if cms_der.len() * 2 > self.contents_hex_len {
            return Err(MpdfuError::usage(format!(
                "the signed payload needs {} bytes but only {} are reserved; \
                 reduce the certificate chain or raise the reserved capacity",
                cms_der.len(),
                self.contents_hex_len / 2
            )));
        }
        let mut bytes = self.bytes.clone();
        let encoded = hex_encode(cms_der);
        bytes[self.contents_offset..self.contents_offset + encoded.len()]
            .copy_from_slice(encoded.as_bytes());
        Ok(bytes)
    }
}

/// One signature dictionary found in a document.
#[derive(Debug, Clone, PartialEq)]
pub struct SignatureEntry {
    /// Zero-based order by object id.
    pub index: usize,
    /// Fully qualified field name, when the dictionary belongs to one.
    pub field_name: Option<String>,
    /// Four `/ByteRange` integers, empty when the entry is malformed.
    pub byte_range: Vec<u64>,
    /// Raw payload between the two ranges (hex-decoded `/Contents`).
    pub contents: Vec<u8>,
    /// `/SubFilter` name.
    pub subfilter: Option<String>,
    /// `/Name` entry.
    pub signer_name: Option<String>,
    /// `/Reason` entry.
    pub reason: Option<String>,
    /// `/Location` entry.
    pub location: Option<String>,
    /// `/M` entry (local clock, as written at signing time).
    pub signing_time: Option<String>,
    /// 1-based page of the widget, when reachable.
    pub page: Option<u32>,
    /// Widget rectangle, when present.
    pub rect: Option<PageBox>,
    /// Total length of the file the signature belongs to.
    pub file_len: u64,
}

impl SignatureEntry {
    /// End offset of the last covered range, when the range is valid.
    #[must_use]
    pub fn covered_end(&self) -> Option<u64> {
        if self.byte_range.len() != 4 {
            return None;
        }
        self.byte_range[2].checked_add(self.byte_range[3])
    }

    /// Whether bytes follow the signed revision (a later incremental
    /// update, another signature, or a modification).
    #[must_use]
    pub fn has_later_revision(&self) -> bool {
        self.covered_end().is_some_and(|end| self.file_len > end)
    }
}

/// Which signatures [`Document::clear_signatures`] removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureSelection {
    /// Every signature field and signature dictionary.
    All,
    /// Zero-based indexes from [`SignatureEntry::index`].
    Indices(Vec<usize>),
    /// Fully qualified field names.
    Names(Vec<String>),
}

/// One removed signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearedSignature {
    /// Index the signature had before clearing.
    pub index: usize,
    /// Field name, when the signature belonged to a field.
    pub field_name: Option<String>,
}

/// Result of clearing signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearReport {
    /// Signatures that were removed.
    pub cleared: Vec<ClearedSignature>,
    /// Signatures still present afterwards.
    pub remaining: usize,
}

impl ClearReport {
    /// Whether anything was removed.
    #[must_use]
    pub fn changed(&self) -> bool {
        !self.cleared.is_empty()
    }
}

impl Document {
    /// Append an incremental signature update and return it with the
    /// final `/ByteRange` already patched.
    ///
    /// The source bytes (and therefore every earlier revision and
    /// signature) are preserved verbatim. For documents opened from an
    /// encrypted file the decrypted image is re-serialised first, so
    /// earlier signatures of the encrypted source cannot be kept; callers
    /// report that as a warning.
    ///
    /// # Errors
    /// Usage category for an unknown page or an unusable existing field;
    /// unsupported-input category when the document structure cannot be
    /// updated; internal category when serialisation fails.
    #[allow(clippy::too_many_lines)] // One incremental update must be built atomically.
    pub fn prepare_signature(&mut self, spec: &SignatureSpec) -> Result<PreparedSignature> {
        let page_id = self
            .inner
            .get_pages()
            .get(&spec.page)
            .copied()
            .ok_or_else(|| {
                MpdfuError::usage(format!(
                    "page {} is out of range; the document has {} page(s)",
                    spec.page,
                    self.page_count()
                ))
            })?;

        // Incremental updates must start from bytes that exactly match the
        // parsed document. Unmodified, unencrypted inputs keep their exact
        // source bytes; anything else is normalised first.
        let (base_bytes, base_doc) = if self.generation == 0 && !self.was_encrypted() {
            if let Some(bytes) = self.source_bytes.clone() {
                (bytes.as_ref().clone(), self.inner.clone())
            } else {
                let bytes = self.to_bytes()?;
                let doc = parse_bytes(&bytes)?;
                (bytes, doc)
            }
        } else {
            let bytes = self.to_bytes()?;
            let doc = parse_bytes(&bytes)?;
            (bytes, doc)
        };
        let mut incremental = IncrementalDocument::create_from(base_bytes, base_doc);

        let existing_fields = collect_fields(incremental.get_prev_documents());
        let (field_name, field_id) = match &spec.field_name {
            Some(name) => {
                let entry = existing_fields
                    .iter()
                    .find(|entry| entry.name == *name && entry.kind == AcroFieldKind::Signature)
                    .ok_or_else(|| {
                        MpdfuError::usage(format!(
                            "no signature field named '{name}' in the document"
                        ))
                    })?;
                if entry.value.is_some() {
                    return Err(MpdfuError::usage(format!(
                        "signature field '{name}' is already signed"
                    )));
                }
                (name.clone(), Some(entry))
            }
            None => (unique_signature_name(&existing_fields), None),
        };

        let catalog = catalog_id(&self.inner)
            .ok_or_else(|| MpdfuError::unsupported("the document has no catalog"))?;
        incremental
            .opt_clone_object_to_new_document(catalog)
            .map_err(|err| map_lopdf(&err))?;
        let acroform_id = ensure_acroform(&mut incremental, catalog)?;

        let appearance_id = match &spec.rect {
            Some(box_) if !spec.appearance.is_empty() => {
                Some(add_appearance(&mut incremental, *box_, &spec.appearance)?)
            }
            _ => None,
        };

        let mut sig_dict = Dictionary::new();
        sig_dict.set(b"Type", Object::Name(b"Sig".to_vec()));
        sig_dict.set(b"Filter", Object::Name(b"Adobe.PPKLite".to_vec()));
        sig_dict.set(b"SubFilter", Object::Name(b"ETSI.CAdES.detached".to_vec()));
        sig_dict.set(
            b"ByteRange",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(BYTE_RANGE_PLACEHOLDER),
                Object::Integer(BYTE_RANGE_PLACEHOLDER),
                Object::Integer(BYTE_RANGE_PLACEHOLDER),
            ]),
        );
        sig_dict.set(
            b"Contents",
            Object::String(vec![0_u8; spec.capacity], StringFormat::Hexadecimal),
        );
        if let Some(time) = &spec.signing_time {
            sig_dict.set(b"M", Object::string_literal(time.as_str()));
        }
        if let Some(name) = &spec.signer_name {
            sig_dict.set(b"Name", Object::string_literal(name.as_str()));
        }
        if let Some(reason) = &spec.reason {
            sig_dict.set(b"Reason", Object::string_literal(reason.as_str()));
        }
        if let Some(location) = &spec.location {
            sig_dict.set(b"Location", Object::string_literal(location.as_str()));
        }
        let sig_id =
            add_object_checked(&mut incremental.new_document, Object::Dictionary(sig_dict))?;

        match field_id {
            Some(entry) => update_existing_field(
                &mut incremental,
                entry,
                sig_id,
                spec.rect,
                appearance_id,
                &field_name,
            )?,
            None => {
                create_signature_field(
                    &mut incremental,
                    acroform_id,
                    page_id,
                    &field_name,
                    sig_id,
                    spec.rect,
                    appearance_id,
                )?;
            }
        }

        set_signature_flags(&mut incremental, acroform_id)?;

        let mut bytes = Vec::new();
        incremental.save_to(&mut bytes).map_err(|err| {
            MpdfuError::internal(format!("could not write the signature update: {err}"))
        })?;

        let (byte_range, contents_offset, contents_hex_len) = patch_byte_range(&mut bytes)?;
        Ok(PreparedSignature {
            bytes,
            byte_range,
            contents_offset,
            contents_hex_len,
            field_name,
        })
    }

    /// Every signature dictionary in the document, in object-id order.
    #[must_use]
    pub fn signature_entries(&self) -> Vec<SignatureEntry> {
        let file_len = self
            .source_bytes
            .as_ref()
            .map_or(0, |bytes| bytes.len() as u64);
        let records = collect_signature_records(&self.inner);
        let fields = collect_fields(&self.inner);
        records
            .into_iter()
            .enumerate()
            .map(|(index, (id, dict))| {
                let byte_range = dict
                    .get(b"ByteRange")
                    .ok()
                    .and_then(|object| resolved_array_owned(&self.inner, object))
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| int_value_u64(&self.inner, item))
                            .collect::<Vec<u64>>()
                    })
                    .unwrap_or_default();
                let contents = contents_from_source(
                    self.source_bytes.as_ref().map(|bytes| bytes.as_slice()),
                    &byte_range,
                )
                .or_else(|| {
                    dict.get(b"Contents").ok().and_then(|object| {
                        match resolve(&self.inner, object) {
                            Some(Object::String(bytes, _)) => Some(bytes.clone()),
                            _ => None,
                        }
                    })
                })
                .unwrap_or_default();
                let field = fields.iter().find(|entry| {
                    entry.kind == AcroFieldKind::Signature
                        && field_references(&self.inner, entry, id)
                });
                let widget = field.and_then(|entry| {
                    entry
                        .widgets
                        .iter()
                        .find(|widget| widget.id.is_some())
                        .map(|widget| (widget, entry))
                });
                let rect = widget.and_then(|(widget, _)| {
                    let widget_id = widget.id?;
                    let dictionary = self.inner.get_dictionary(widget_id).ok()?;
                    let raw = dictionary.get(b"Rect").ok()?;
                    crate::document::box_from_array(&self.inner, raw)
                });
                SignatureEntry {
                    index,
                    field_name: field.map(|entry| entry.name.clone()),
                    byte_range,
                    contents,
                    subfilter: dict_name(&self.inner, &dict, b"SubFilter"),
                    signer_name: dict_text(&self.inner, &dict, b"Name"),
                    reason: dict_text(&self.inner, &dict, b"Reason"),
                    location: dict_text(&self.inner, &dict, b"Location"),
                    signing_time: dict_text(&self.inner, &dict, b"M"),
                    page: widget.and_then(|(widget, _)| widget.page_number),
                    rect,
                    file_len,
                }
            })
            .collect()
    }

    /// The bytes covered by a signature's `/ByteRange` (the concatenation
    /// of its two ranges), for digest and CMS verification.
    ///
    /// # Errors
    /// Unsupported-input category when the document was not opened from
    /// bytes or the range is malformed or outside the file.
    pub fn signed_data(&self, entry: &SignatureEntry) -> Result<Vec<u8>> {
        let bytes = self.source_bytes.as_deref().ok_or_else(|| {
            MpdfuError::unsupported(
                "the document was not opened from bytes; signatures cannot be verified",
            )
        })?;
        let [first, first_len, second, second_len] = four_ranges(&entry.byte_range)?;
        let first_end = first
            .checked_add(first_len)
            .ok_or_else(|| MpdfuError::unsupported("the signature byte range overflows"))?;
        let second_end = second
            .checked_add(second_len)
            .ok_or_else(|| MpdfuError::unsupported("the signature byte range overflows"))?;
        let file_len = bytes.len() as u64;
        if first_end > second || second_end > file_len {
            return Err(MpdfuError::unsupported(
                "the signature byte range does not fit the document",
            ));
        }
        // The bounds above guarantee these offsets fit the byte slice;
        // checked conversion keeps 32-bit targets safe too.
        let overflow =
            || MpdfuError::unsupported("the signature byte range does not fit the document");
        let first = usize::try_from(first).map_err(|_| overflow())?;
        let first_end = usize::try_from(first_end).map_err(|_| overflow())?;
        let second = usize::try_from(second).map_err(|_| overflow())?;
        let second_end = usize::try_from(second_end).map_err(|_| overflow())?;
        let mut out = Vec::with_capacity(first_end - first + (second_end - second));
        out.extend_from_slice(&bytes[first..first_end]);
        out.extend_from_slice(&bytes[second..second_end]);
        Ok(out)
    }

    /// Remove signature fields, widgets, and dictionaries from the
    /// in-memory document, pruning objects that become unreachable.
    ///
    /// The caller saves the result as a full rewrite, so the output holds
    /// no signature objects for the cleared selections.
    ///
    /// # Errors
    /// Usage category when a selected index or name matches nothing.
    #[allow(clippy::too_many_lines)] // Selection, removal, and AcroForm repair form one operation.
    pub fn clear_signatures(&mut self, selection: &SignatureSelection) -> Result<ClearReport> {
        let records = collect_signature_records(&self.inner);
        let entries = self.signature_entries();
        let fields = collect_fields(&self.inner);

        let selected: Vec<usize> = match selection {
            SignatureSelection::All => entries.iter().map(|entry| entry.index).collect(),
            SignatureSelection::Indices(indices) => {
                for index in indices {
                    if !entries.iter().any(|entry| entry.index == *index) {
                        return Err(MpdfuError::usage(format!(
                            "no signature with index {index}; the document has {} signature(s)",
                            entries.len()
                        )));
                    }
                }
                indices.clone()
            }
            SignatureSelection::Names(names) => {
                for name in names {
                    if !entries
                        .iter()
                        .any(|entry| entry.field_name.as_deref() == Some(name.as_str()))
                    {
                        return Err(MpdfuError::usage(format!(
                            "no signature field named '{name}'"
                        )));
                    }
                }
                entries
                    .iter()
                    .filter(|entry| {
                        entry
                            .field_name
                            .as_ref()
                            .is_some_and(|name| names.contains(name))
                    })
                    .map(|entry| entry.index)
                    .collect()
            }
        };

        let selected_names: HashSet<String> = entries
            .iter()
            .filter(|entry| selected.contains(&entry.index))
            .filter_map(|entry| entry.field_name.clone())
            .collect();
        let mut remove_objects: HashSet<ObjectId> = HashSet::new();
        let mut cleared = Vec::new();
        for (index, (id, _)) in records.iter().enumerate() {
            let entry = entries.iter().find(|entry| entry.index == index);
            let Some(entry) = entry else { continue };
            if selected.contains(&entry.index) {
                remove_objects.insert(*id);
                cleared.push(ClearedSignature {
                    index: entry.index,
                    field_name: entry.field_name.clone(),
                });
            }
        }

        // Signature fields (and their widgets) belonging to the selection.
        let mut remove_fields: HashSet<ObjectId> = HashSet::new();
        for field in &fields {
            let selected_field = selected_names.contains(&field.name)
                || (*selection == SignatureSelection::All
                    && field.kind == AcroFieldKind::Signature);
            if selected_field && field.kind == AcroFieldKind::Signature {
                if let Some(id) = field.node_id {
                    remove_fields.insert(id);
                }
                for widget in &field.widgets {
                    if let Some(id) = widget.id {
                        remove_fields.insert(id);
                    }
                }
            }
        }
        if *selection == SignatureSelection::All {
            for (&id, object) in &self.inner.objects {
                if object_is_signature_dict(object) {
                    remove_objects.insert(id);
                }
            }
        }
        remove_objects.extend(remove_fields.iter().copied());

        // Drop `/V` references to removed signature dictionaries.
        let mut value_holders: Vec<ObjectId> = remove_fields.iter().copied().collect();
        for field in &fields {
            if selected_names.contains(&field.name) {
                value_holders.extend(field.ancestors.iter().copied());
                if let Some(id) = field.node_id {
                    value_holders.push(id);
                }
                for widget in &field.widgets {
                    if let Some(id) = widget.id {
                        value_holders.push(id);
                    }
                }
            }
        }
        for id in value_holders {
            if let Ok(dict) = self.inner.get_dictionary_mut(id) {
                if dict
                    .get(b"V")
                    .ok()
                    .and_then(|object| object.as_reference().ok())
                    .is_some_and(|reference| remove_objects.contains(&reference))
                {
                    dict.remove(b"V");
                }
            }
        }

        remove_from_annots(&mut self.inner, &remove_objects);

        if let Some(catalog) = catalog_id(&self.inner) {
            let acroform_id = self
                .inner
                .get_dictionary(catalog)
                .ok()
                .and_then(|dict| dict.get(b"AcroForm").ok())
                .and_then(|object| object.as_reference().ok());
            if let Some(acroform_id) = acroform_id {
                let fields = self
                    .inner
                    .get_dictionary(acroform_id)
                    .ok()
                    .and_then(|dict| dict.get(b"Fields").ok().cloned())
                    .and_then(|object| resolved_array_owned(&self.inner, &object))
                    .unwrap_or_default();
                let kept = prune_field_entries(&mut self.inner, &fields, &remove_objects);
                if let Ok(dict) = self.inner.get_dictionary_mut(acroform_id) {
                    dict.set(b"Fields", Object::Array(kept));
                    let flags = dict
                        .get(b"SigFlags")
                        .ok()
                        .and_then(|object| object.as_i64().ok())
                        .unwrap_or(0);
                    dict.set(b"SigFlags", Object::Integer(flags & !1));
                }
            }
        }

        for id in &remove_objects {
            self.inner.objects.remove(id);
        }
        self.inner.prune_objects();
        self.touch();
        Ok(ClearReport {
            cleared,
            remaining: self.signature_entries().len(),
        })
    }
}

fn map_lopdf(err: &lopdf::Error) -> MpdfuError {
    MpdfuError::internal(format!("could not update the document structure: {err}"))
}

fn parse_bytes(bytes: &[u8]) -> Result<lopdf::Document> {
    lopdf::Document::load_mem(bytes).map_err(|err| {
        MpdfuError::unsupported(format!("could not parse the document bytes: {err}"))
    })
}

fn unique_signature_name(fields: &[crate::form_field::FieldEntry]) -> String {
    let names: HashSet<&str> = fields.iter().map(|entry| entry.name.as_str()).collect();
    for number in 1..=u32::MAX {
        let candidate = format!("Signature{number}");
        if !names.contains(candidate.as_str()) {
            return candidate;
        }
    }
    "Signature".to_owned()
}

/// Signature dictionaries in the document: `(object id, owned dictionary)`.
fn collect_signature_records(doc: &lopdf::Document) -> Vec<(ObjectId, Dictionary)> {
    let mut records: Vec<(ObjectId, Dictionary)> = doc
        .objects
        .iter()
        .filter_map(|(id, object)| match object {
            Object::Dictionary(dict) if object_is_signature_dict(object) => {
                Some((*id, dict.clone()))
            }
            Object::Stream(stream) if object_is_signature_dict(object) => {
                Some((*id, stream.dict.clone()))
            }
            _ => None,
        })
        .collect();
    records.sort_by_key(|(id, _)| *id);
    records
}

/// Whether an object is a signature dictionary (`/Type /Sig` or a
/// dictionary carrying both `/ByteRange` and `/Contents`).
fn object_is_signature_dict(object: &Object) -> bool {
    let dict = match object {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &stream.dict,
        _ => return false,
    };
    if dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"Sig") {
        return true;
    }
    dict.has(b"ByteRange") && dict.has(b"Contents")
}

fn dict_name(doc: &lopdf::Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let object = dict.get(key).ok()?;
    match resolve(doc, object)? {
        Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

fn dict_text(doc: &lopdf::Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let object = dict.get(key).ok()?;
    text_value(doc, object)
}

fn int_value_u64(doc: &lopdf::Document, object: &Object) -> Option<u64> {
    let resolved = resolve(doc, object)?;
    match resolved {
        Object::Integer(value) => u64::try_from(*value).ok(),
        Object::Real(value) => {
            let number = f64::from(*value);
            // Below 2^53 every integral f64 is exact, so the cast is lossless.
            if number.fract() == 0.0 && (0.0..EXACT_INTEGER_LIMIT).contains(&number) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let converted = number as u64;
                Some(converted)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether a field's effective value is the signature dictionary `sig_id`.
fn field_references(
    doc: &lopdf::Document,
    field: &crate::form_field::FieldEntry,
    sig_id: ObjectId,
) -> bool {
    if let Some(Object::Reference(id)) = &field.value {
        if *id == sig_id {
            return true;
        }
    }
    for widget in &field.widgets {
        let Some(widget_id) = widget.id else {
            continue;
        };
        if let Ok(dict) = doc.get_dictionary(widget_id) {
            if let Ok(Object::Reference(id)) = dict.get(b"V") {
                if *id == sig_id {
                    return true;
                }
            }
        }
    }
    false
}

fn four_ranges(byte_range: &[u64]) -> Result<[u64; 4]> {
    if byte_range.len() != 4 {
        return Err(MpdfuError::unsupported(
            "the signature /ByteRange is malformed",
        ));
    }
    Ok([byte_range[0], byte_range[1], byte_range[2], byte_range[3]])
}

/// Hex-decode the `/Contents` payload sitting between the two ranges.
fn contents_from_source(source: Option<&[u8]>, byte_range: &[u64]) -> Option<Vec<u8>> {
    let source = source?;
    let [first, first_len, second, _] = four_ranges(byte_range).ok()?;
    let start = usize::try_from(first.checked_add(first_len)?).ok()?;
    let end = usize::try_from(second).ok()?;
    let slice = source.get(start..end)?;
    let text = std::str::from_utf8(slice).ok()?.trim();
    let text = text.strip_prefix('<').unwrap_or(text);
    let text = text.strip_suffix('>').unwrap_or(text);
    hex_decode(text)
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        out.push(u8::try_from((high << 4) | low).ok()?);
    }
    Some(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// Locate the `/ByteRange` array and `/Contents` placeholder in the
/// serialised update, patch the range values in place, and report the
/// placeholder position and length.
fn patch_byte_range(bytes: &mut [u8]) -> Result<([u64; 4], usize, usize)> {
    let marker = b"/ByteRange";
    let position = bytes
        .windows(marker.len())
        .rposition(|window| window == marker)
        .ok_or_else(|| MpdfuError::internal("the signature update has no /ByteRange"))?;
    let after = position + marker.len();
    let open = bytes[after..]
        .iter()
        .position(|byte| *byte == b'[')
        .map(|offset| after + offset)
        .ok_or_else(|| MpdfuError::internal("the signature /ByteRange array is missing"))?;

    // Collect the digit spans of the four integers.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut index = open + 1;
    while index < bytes.len() && bytes[index] != b']' {
        if bytes[index].is_ascii_digit() {
            let start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
            spans.push((start, index));
        } else {
            index += 1;
        }
    }
    if spans.len() != 4 {
        return Err(MpdfuError::internal(
            "the signature /ByteRange does not have four integers",
        ));
    }
    let widths: Vec<usize> = spans.iter().map(|(start, end)| end - start).collect();
    if widths[0] != 1 || widths[1..].iter().any(|width| *width != 10) {
        return Err(MpdfuError::internal(
            "the signature /ByteRange placeholder has an unexpected width",
        ));
    }

    let contents_marker = b"/Contents";
    let contents_position = bytes[after..]
        .windows(contents_marker.len())
        .position(|window| window == contents_marker)
        .map(|offset| after + offset + contents_marker.len())
        .ok_or_else(|| MpdfuError::internal("the signature update has no /Contents"))?;
    let open_angle = bytes[contents_position..]
        .iter()
        .position(|byte| *byte == b'<')
        .map(|offset| contents_position + offset)
        .ok_or_else(|| MpdfuError::internal("the /Contents placeholder is not a hex string"))?;
    let close_angle = bytes[open_angle..]
        .iter()
        .position(|byte| *byte == b'>')
        .map(|offset| open_angle + offset)
        .ok_or_else(|| MpdfuError::internal("the /Contents placeholder is unterminated"))?;
    let contents_offset = open_angle + 1;
    let contents_hex_len = close_angle - contents_offset;

    let second = open_angle as u64;
    let fourth = (bytes.len() as u64)
        .checked_sub(close_angle as u64 + 1)
        .ok_or_else(|| MpdfuError::internal("the signature range is out of bounds"))?;
    let byte_range = [0_u64, second, close_angle as u64 + 1, fourth];

    for (slot, (start, end)) in spans.iter().enumerate() {
        let value = byte_range[slot];
        let width = end - start;
        let text = format!("{value:0width$}");
        if text.len() != width {
            return Err(MpdfuError::internal(
                "a /ByteRange value does not fit its placeholder",
            ));
        }
        bytes[*start..*end].copy_from_slice(text.as_bytes());
    }
    Ok((byte_range, contents_offset, contents_hex_len))
}

fn ensure_acroform(incremental: &mut IncrementalDocument, catalog: ObjectId) -> Result<ObjectId> {
    let existing = incremental
        .get_prev_documents()
        .get_dictionary(catalog)
        .ok()
        .and_then(|dict| dict.get(b"AcroForm").ok().cloned());
    let acroform_id = match existing {
        Some(Object::Reference(id)) => {
            incremental
                .opt_clone_object_to_new_document(id)
                .map_err(|err| map_lopdf(&err))?;
            id
        }
        Some(other) => {
            let dict = incremental
                .get_prev_documents()
                .dereference(&other)
                .ok()
                .and_then(|(_, object)| object.as_dict().ok().cloned())
                .unwrap_or_default();
            add_object_checked(&mut incremental.new_document, Object::Dictionary(dict))?
        }
        None => {
            let mut dict = Dictionary::new();
            dict.set(b"Fields", Object::Array(Vec::new()));
            add_object_checked(&mut incremental.new_document, Object::Dictionary(dict))?
        }
    };
    let catalog_dict = incremental
        .new_document
        .get_dictionary_mut(catalog)
        .map_err(|err| MpdfuError::internal(format!("could not update the catalog: {err}")))?;
    catalog_dict.set(b"AcroForm", Object::Reference(acroform_id));
    Ok(acroform_id)
}

fn set_signature_flags(incremental: &mut IncrementalDocument, acroform: ObjectId) -> Result<()> {
    let dict = incremental
        .new_document
        .get_dictionary_mut(acroform)
        .map_err(|err| {
            MpdfuError::internal(format!("could not update the form dictionary: {err}"))
        })?;
    let current = dict
        .get(b"SigFlags")
        .ok()
        .and_then(|object| object.as_i64().ok())
        .unwrap_or(0);
    dict.set(b"SigFlags", Object::Integer(current | 3));
    Ok(())
}

fn append_reference_to_array(
    incremental: &mut IncrementalDocument,
    holder: ObjectId,
    key: &[u8],
    reference: ObjectId,
) -> Result<()> {
    let mut items = incremental
        .get_prev_documents()
        .get_dictionary(holder)
        .ok()
        .and_then(|dict| dict.get(key).ok().cloned())
        .and_then(|object| resolved_array_owned(incremental.get_prev_documents(), &object))
        .unwrap_or_default();
    items.push(Object::Reference(reference));
    let dict = incremental
        .new_document
        .get_dictionary_mut(holder)
        .map_err(|err| {
            MpdfuError::internal(format!("could not update a document dictionary: {err}"))
        })?;
    dict.set(key.to_vec(), Object::Array(items));
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "one field creation carries the placement, metadata, and appearance context"
)]
fn create_signature_field(
    incremental: &mut IncrementalDocument,
    acroform: ObjectId,
    page_id: ObjectId,
    name: &str,
    sig_id: ObjectId,
    rect: Option<PageBox>,
    appearance: Option<ObjectId>,
) -> Result<ObjectId> {
    let mut widget = Dictionary::new();
    widget.set(b"Type", Object::Name(b"Annot".to_vec()));
    widget.set(b"Subtype", Object::Name(b"Widget".to_vec()));
    widget.set(b"FT", Object::Name(b"Sig".to_vec()));
    widget.set(b"T", Object::string_literal(name));
    widget.set(b"Ff", Object::Integer(0));
    widget.set(b"V", Object::Reference(sig_id));
    widget.set(b"F", Object::Integer(132));
    widget.set(b"P", Object::Reference(page_id));
    let (x1, y1, x2, y2) = match rect {
        Some(box_) => (box_.x1, box_.y1, box_.x2, box_.y2),
        None => (0.0, 0.0, 0.0, 0.0),
    };
    widget.set(
        b"Rect",
        Object::Array(vec![
            crate::document::number_object(x1),
            crate::document::number_object(y1),
            crate::document::number_object(x2),
            crate::document::number_object(y2),
        ]),
    );
    if let Some(appearance) = appearance {
        let mut ap = Dictionary::new();
        ap.set(b"N", Object::Reference(appearance));
        widget.set(b"AP", Object::Dictionary(ap));
    }
    let widget_id = add_object_checked(&mut incremental.new_document, Object::Dictionary(widget))?;

    incremental
        .opt_clone_object_to_new_document(page_id)
        .map_err(|err| map_lopdf(&err))?;
    append_reference_to_array(incremental, page_id, b"Annots", widget_id)?;
    append_reference_to_array(incremental, acroform, b"Fields", widget_id)?;
    Ok(widget_id)
}

fn update_existing_field(
    incremental: &mut IncrementalDocument,
    field: &crate::form_field::FieldEntry,
    sig_id: ObjectId,
    rect: Option<PageBox>,
    appearance: Option<ObjectId>,
    name: &str,
) -> Result<()> {
    let node_id = field.node_id.ok_or_else(|| {
        MpdfuError::usage(format!(
            "signature field '{name}' is not an indirect object"
        ))
    })?;
    incremental
        .opt_clone_object_to_new_document(node_id)
        .map_err(|err| map_lopdf(&err))?;
    let widget_id = field
        .widgets
        .iter()
        .find_map(|widget| widget.id)
        .unwrap_or(node_id);
    if widget_id != node_id {
        incremental
            .opt_clone_object_to_new_document(widget_id)
            .map_err(|err| map_lopdf(&err))?;
    }
    {
        let node = incremental
            .new_document
            .get_dictionary_mut(node_id)
            .map_err(|err| {
                MpdfuError::internal(format!("could not update the signature field: {err}"))
            })?;
        node.set(b"V", Object::Reference(sig_id));
    }
    if let Ok(widget) = incremental.new_document.get_dictionary_mut(widget_id) {
        if let Some(box_) = rect {
            widget.set(
                b"Rect",
                Object::Array(vec![
                    crate::document::number_object(box_.x1),
                    crate::document::number_object(box_.y1),
                    crate::document::number_object(box_.x2),
                    crate::document::number_object(box_.y2),
                ]),
            );
        }
        if let Some(appearance) = appearance {
            let mut ap = Dictionary::new();
            ap.set(b"N", Object::Reference(appearance));
            widget.set(b"AP", Object::Dictionary(ap));
        }
    }
    Ok(())
}

fn add_appearance(
    incremental: &mut IncrementalDocument,
    rect: PageBox,
    appearance: &SignatureAppearance,
) -> Result<ObjectId> {
    let width = rect.width().max(1.0);
    let height = rect.height().max(1.0);
    let mut resources = Dictionary::new();
    let mut fonts = Dictionary::new();
    let mut helvetica = Dictionary::new();
    helvetica.set(b"Type", Object::Name(b"Font".to_vec()));
    helvetica.set(b"Subtype", Object::Name(b"Type1".to_vec()));
    helvetica.set(b"BaseFont", Object::Name(b"Helvetica".to_vec()));
    helvetica.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    fonts.set(b"Helv", Object::Dictionary(helvetica));
    resources.set(b"Font", Object::Dictionary(fonts));

    let mut content = String::new();
    content.push_str("q\n");
    content.push_str("1 1 1 rg\n");
    let _ = writeln!(content, "0 0 {width:.2} {height:.2} re f");
    content.push_str("0.6 0.6 0.6 RG 0.75 w\n");
    let _ = writeln!(
        content,
        "0.4 0.4 {:.2} {:.2} re S",
        width - 0.8,
        height - 0.8
    );

    let mut text_top = height - 6.0;
    if let Some(image) = &appearance.image {
        let image_id = add_image_xobject(incremental, image)?;
        let mut xobjects = Dictionary::new();
        xobjects.set(b"ImSig".to_vec(), Object::Reference(image_id));
        resources.set(b"XObject", Object::Dictionary(xobjects));
        let available_width = (width - 8.0).max(1.0);
        let available_height = (height * 0.55).max(1.0);
        let scale = (available_width / f64::from(image.width))
            .min(available_height / f64::from(image.height));
        let drawn_width = f64::from(image.width) * scale;
        let drawn_height = f64::from(image.height) * scale;
        let x = (width - drawn_width) / 2.0;
        let y = height - 4.0 - drawn_height;
        let _ = writeln!(
            content,
            "q {drawn_width:.2} 0 0 {drawn_height:.2} {x:.2} {y:.2} cm /ImSig Do Q"
        );
        text_top = y - 4.0;
    }

    let mut y = text_top;
    for line in &appearance.lines {
        if y < 8.0 {
            break;
        }
        let _ = writeln!(
            content,
            "BT /Helv 8 Tf 0 0 0 rg 4 {y:.2} Td ({}) Tj ET",
            escape_text(line)
        );
        y -= 11.0;
    }
    content.push_str("Q\n");

    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"XObject".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Form".to_vec()));
    dict.set(
        b"BBox",
        Object::Array(vec![
            Object::Integer(0),
            Object::Integer(0),
            crate::document::number_object(width),
            crate::document::number_object(height),
        ]),
    );
    dict.set(b"Resources", Object::Dictionary(resources));
    let stream = Stream::new(dict, content.into_bytes());
    add_object_checked(&mut incremental.new_document, Object::Stream(stream))
}

fn add_image_xobject(incremental: &mut IncrementalDocument, image: &PdfImage) -> Result<ObjectId> {
    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"XObject".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Image".to_vec()));
    dict.set(b"Width", Object::Integer(i64::from(image.width)));
    dict.set(b"Height", Object::Integer(i64::from(image.height)));
    dict.set(
        b"ColorSpace",
        Object::Name(image.color_space.pdf_name().as_bytes().to_vec()),
    );
    dict.set(b"BitsPerComponent", Object::Integer(8));
    let stream = Stream::new(dict, image.data.clone());
    add_object_checked(&mut incremental.new_document, Object::Stream(stream))
}

/// Escape a line for a PDF literal string and map unsupported
/// characters to `?` (`WinAnsi` is the only appearance encoding).
fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        let byte = win_ansi_byte(character);
        match byte {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(char::from(byte));
            }
            _ => out.push(char::from(byte)),
        }
    }
    out
}

fn win_ansi_byte(character: char) -> u8 {
    let code = u32::from(character);
    match code {
        0x20..=0x7E => return u8::try_from(code).unwrap_or(b'?'),
        _ if character.is_ascii_control() => return b' ',
        _ => {}
    }
    match character {
        '\u{00A0}'..='\u{00FF}' => u8::try_from(code).unwrap_or(b'?'),
        '\u{20AC}' => 0x80,
        '\u{201A}' => 0x82,
        '\u{0192}' => 0x83,
        '\u{201E}' => 0x84,
        '\u{2026}' => 0x85,
        '\u{2020}' => 0x86,
        '\u{2021}' => 0x87,
        '\u{02C6}' => 0x88,
        '\u{2030}' => 0x89,
        '\u{0160}' => 0x8A,
        '\u{2039}' => 0x8B,
        '\u{0152}' => 0x8C,
        '\u{017D}' => 0x8E,
        '\u{2018}' => 0x91,
        '\u{2019}' => 0x92,
        '\u{201C}' => 0x93,
        '\u{201D}' => 0x94,
        '\u{2022}' => 0x95,
        '\u{2013}' => 0x96,
        '\u{2014}' => 0x97,
        '\u{02DC}' => 0x98,
        '\u{2122}' => 0x99,
        '\u{0161}' => 0x9A,
        '\u{203A}' => 0x9B,
        '\u{0153}' => 0x9C,
        '\u{017E}' => 0x9E,
        '\u{0178}' => 0x9F,
        _ => b'?',
    }
}

fn remove_from_annots(doc: &mut lopdf::Document, remove: &HashSet<ObjectId>) {
    let pages: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    for page in pages {
        let Ok(dict) = doc.get_dictionary_mut(page) else {
            continue;
        };
        let Ok(annots) = dict.get_mut(b"Annots") else {
            continue;
        };
        let Ok(items) = annots.as_array_mut() else {
            continue;
        };
        items.retain(|item| match item {
            Object::Reference(id) => !remove.contains(id),
            _ => true,
        });
    }
}

/// Filter a field list, recursing into `/Kids` and writing the filtered
/// child arrays back onto the actual field objects.
fn prune_field_entries(
    doc: &mut lopdf::Document,
    fields: &[Object],
    remove: &HashSet<ObjectId>,
) -> Vec<Object> {
    let mut kept = Vec::new();
    for field in fields {
        match field {
            Object::Reference(id) => {
                if remove.contains(id) {
                    continue;
                }
                let kids = doc
                    .get_dictionary(*id)
                    .ok()
                    .and_then(|dict| dict.get(b"Kids").ok().cloned())
                    .and_then(|object| resolved_array_owned(doc, &object));
                if let Some(kids) = kids {
                    let filtered = prune_field_entries(doc, &kids, remove);
                    if let Ok(dict) = doc.get_dictionary_mut(*id) {
                        dict.set(b"Kids", Object::Array(filtered));
                    }
                }
                kept.push(field.clone());
            }
            Object::Dictionary(dict) => {
                let mut clone = dict.clone();
                let kids = dict
                    .get(b"Kids")
                    .ok()
                    .and_then(|object| resolved_array_owned(doc, object));
                if let Some(kids) = kids {
                    clone.set(
                        b"Kids",
                        Object::Array(prune_field_entries(doc, &kids, remove)),
                    );
                }
                if clone.get(b"FT").and_then(Object::as_name).ok() != Some(b"Sig") {
                    kept.push(Object::Dictionary(clone));
                }
            }
            other => kept.push(other.clone()),
        }
    }
    kept
}
