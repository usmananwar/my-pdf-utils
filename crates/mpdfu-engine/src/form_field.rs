//! Interactive-form field discovery and editing on [`Document`]:
//! inspection, fill, create, property edits, move/resize, delete, and
//! reset.
//!
//! Field names are fully qualified dot-joined names assembled from the
//! `/T` entries along the field tree. Widgets are the page annotations of
//! a field; a field may merge itself and its widget into one dictionary or
//! keep widget kids. Operations validate before mutating, refuse
//! duplicate names instead of writing the wrong field, and report
//! limitations (XFA, signature fields, push buttons) instead of silently
//! dropping form structure.
//!
//! ### Documented policies
//!
//! - Filling a duplicated name is refused; resolve collisions first
//!   ([`Document::resolve_form_field_collisions`]).
//! - A push button carries a declared action, never a value: filling it is
//!   a usage error. A signature field is filled by the signing workflow,
//!   which is not part of this build: filling it reports that limitation.
//! - Documents whose form is XFA-based (XFA and no `AcroForm` fields) are
//!   preserved untouched and refused for edits with a clear message.
//!   Hybrid documents (both XFA and `AcroForm` fields) can be edited, and the
//!   XFA packet is preserved untouched with a warning.
//! - Renaming reparents the field into the requested dot-joined path and
//!   refuses a name that already exists.

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Object, ObjectId};
use mpdfu_runtime::{MpdfuError, Result};

use crate::Document;
use crate::document::{
    annot_ref_ids, catalog_id, dict_name, int_value, page_ids, resolve, resolved_array_owned,
    resolved_dict_owned, text_value,
};
use crate::form_appearance::{
    ButtonState, appearance_stream, check_content, checked_rect, combo_content, ensure_acroform,
    ensure_form_font, list_content, name as pdf_name, parse_da, pdf_name_bytes,
    push_button_content, radio_content, rect_object, set_normal_appearance, set_widget_state,
    signature_content, text_content, text_object, widget_on_state, widget_rect,
};
use crate::model::{
    AcroFieldEdit, AcroFieldInfo, AcroFieldKind, AcroFormReport, FieldAlignment, FormFieldChange,
    FormOperationSummary, NewAcroField, PageTabOrder, PushButtonAction, XfaInfo,
};

/// Read-only flag (`/Ff` bit 1).
const FLAG_READ_ONLY: i64 = 1;
/// Required flag (`/Ff` bit 2).
const FLAG_REQUIRED: i64 = 1 << 1;
/// Multiline text flag (`/Ff` bit 13).
const FLAG_MULTILINE: i64 = 1 << 12;
/// Radio-button flag (`/Ff` bit 16).
const FLAG_RADIO: i64 = 1 << 15;
/// Push-button flag (`/Ff` bit 17).
const FLAG_PUSH_BUTTON: i64 = 1 << 16;
/// Combo-box flag (`/Ff` bit 18).
const FLAG_COMBO: i64 = 1 << 17;
/// Editable combo-box flag (`/Ff` bit 19).
const FLAG_EDIT: i64 = 1 << 18;
/// Multi-select list flag (`/Ff` bit 22).
const FLAG_MULTI_SELECT: i64 = 1 << 21;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn unsupported(message: impl Into<String>) -> MpdfuError {
    MpdfuError::unsupported(message)
}

/// One widget annotation of a field.
#[derive(Debug, Clone)]
pub(crate) struct Widget {
    /// Object id when the widget is an indirect object.
    pub id: Option<ObjectId>,
    /// 1-based page carrying it, when reachable from a page.
    pub page_number: Option<u32>,
}

/// One terminal field with its effective (inherited) properties.
#[derive(Debug, Clone)]
pub(crate) struct FieldEntry {
    /// Fully qualified name.
    pub name: String,
    /// Field-node object id.
    pub node_id: Option<ObjectId>,
    /// Direct parent field node (`None` = top-level in `/Fields`).
    pub parent_id: Option<ObjectId>,
    /// Field ancestors from the top level down (excluding the node).
    pub ancestors: Vec<ObjectId>,
    /// Field kind.
    pub kind: AcroFieldKind,
    /// Effective `/Ff` flags.
    pub flags: i64,
    /// Effective `/V` object.
    pub value: Option<Object>,
    /// Effective `/DV` object.
    pub default_value: Option<Object>,
    /// Effective `/TU` text.
    pub tooltip: Option<String>,
    /// Effective `/Opt` entries.
    pub options: Vec<Object>,
    /// Effective `/DA` text.
    pub da: Option<String>,
    /// Effective `/Q` alignment.
    pub alignment: FieldAlignment,
    /// Widget annotations.
    pub widgets: Vec<Widget>,
}

impl FieldEntry {
    /// 1-based pages of the widgets, sorted and deduplicated.
    pub fn page_numbers(&self) -> Vec<u32> {
        let mut pages: Vec<u32> = self
            .widgets
            .iter()
            .filter_map(|widget| widget.page_number)
            .collect();
        pages.sort_unstable();
        pages.dedup();
        pages
    }
}

/// Inherited properties while walking the field tree.
#[derive(Debug, Clone, Default)]
struct Inherited {
    ft: Option<String>,
    flags: Option<i64>,
    value: Option<Object>,
    default_value: Option<Object>,
    tooltip: Option<String>,
    da: Option<String>,
    alignment: Option<i64>,
    options: Option<Vec<Object>>,
}

/// Map every widget object id to its 1-based page number.
pub(crate) fn widget_pages(doc: &lopdf::Document) -> HashMap<ObjectId, u32> {
    let mut map = HashMap::new();
    for (page_number, page_id) in doc.get_pages() {
        for widget in annot_ref_ids(doc, page_id) {
            map.entry(widget).or_insert(page_number);
        }
    }
    map
}

fn dict_object(dict: &Dictionary, key: &[u8]) -> Option<Object> {
    dict.get(key).ok().cloned()
}

fn dict_int(doc: &lopdf::Document, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    dict.get(key).ok().and_then(|object| int_value(doc, object))
}

fn dict_text(doc: &lopdf::Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    dict.get(key)
        .ok()
        .and_then(|object| text_value(doc, object))
}

fn dict_options(doc: &lopdf::Document, dict: &Dictionary) -> Option<Vec<Object>> {
    let raw = dict.get(b"Opt").ok()?;
    resolved_array_owned(doc, raw)
}

/// Kind from an effective `/FT` and `/Ff`.
fn field_kind(field_type: Option<&str>, flags: i64) -> AcroFieldKind {
    match field_type {
        Some("Tx") => AcroFieldKind::Text,
        Some("Btn") if flags & FLAG_PUSH_BUTTON != 0 => AcroFieldKind::PushButton,
        Some("Btn") if flags & FLAG_RADIO != 0 => AcroFieldKind::RadioGroup,
        Some("Btn") => AcroFieldKind::CheckBox,
        Some("Ch") if flags & FLAG_COMBO != 0 => AcroFieldKind::ComboBox,
        Some("Ch") => AcroFieldKind::ListBox,
        Some("Sig") => AcroFieldKind::Signature,
        _ => AcroFieldKind::Unknown,
    }
}

fn is_widget_only(dict: &Dictionary) -> bool {
    dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Widget")
        && !dict.has(b"T")
        && !dict.has(b"FT")
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "bounded recursive walk carries the inherited state explicitly"
)]
fn walk_fields(
    doc: &lopdf::Document,
    entry: &Object,
    prefix: &str,
    inherited: &Inherited,
    parent_id: Option<ObjectId>,
    ancestors: &[ObjectId],
    widget_pages: &HashMap<ObjectId, u32>,
    out: &mut Vec<FieldEntry>,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    let id = entry.as_reference().ok();
    if let Some(id) = id {
        if !visited.insert(id) {
            return;
        }
    }
    let Some(dict) = resolved_dict_owned(doc, entry) else {
        return;
    };
    let own_name = dict.get(b"T").ok().and_then(|o| text_value(doc, o));
    let full_name = match (prefix.is_empty(), own_name) {
        (true, Some(own)) => own,
        (false, Some(own)) => format!("{prefix}.{own}"),
        (false, None) => prefix.to_owned(),
        (true, None) => String::new(),
    };
    let field_type = dict_name(doc, &dict, b"FT").or_else(|| inherited.ft.clone());
    let flags = dict_int(doc, &dict, b"Ff").or(inherited.flags).unwrap_or(0);
    let value = dict_object(&dict, b"V").or_else(|| inherited.value.clone());
    let default_value = dict_object(&dict, b"DV").or_else(|| inherited.default_value.clone());
    let tooltip = dict_text(doc, &dict, b"TU").or_else(|| inherited.tooltip.clone());
    let da = dict_text(doc, &dict, b"DA").or_else(|| inherited.da.clone());
    let alignment = dict_int(doc, &dict, b"Q").or(inherited.alignment);
    let options = dict_options(doc, &dict).or_else(|| inherited.options.clone());

    let kids = dict
        .get(b"Kids")
        .ok()
        .and_then(|o| resolved_array_owned(doc, o))
        .unwrap_or_default();
    let mut field_kids: Vec<Object> = Vec::new();
    let mut widgets: Vec<Widget> = Vec::new();
    for kid in &kids {
        let Some(kid_dict) = resolved_dict_owned(doc, kid) else {
            continue;
        };
        if is_widget_only(&kid_dict) {
            let kid_id = kid.as_reference().ok();
            widgets.push(Widget {
                id: kid_id,
                page_number: kid_id.and_then(|kid_id| widget_pages.get(&kid_id).copied()),
            });
        } else {
            field_kids.push(kid.clone());
        }
    }
    let widget_here = dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Widget")
        || (dict.has(b"Rect") && field_kids.is_empty());
    if widget_here {
        if let Some(id) = id {
            widgets.push(Widget {
                id: Some(id),
                page_number: widget_pages.get(&id).copied(),
            });
        }
    }

    let kind = field_kind(field_type.as_deref(), flags);
    if field_kids.is_empty() {
        if !full_name.is_empty() {
            out.push(FieldEntry {
                name: full_name.clone(),
                node_id: id,
                parent_id,
                ancestors: ancestors.to_vec(),
                kind,
                flags,
                value: value.clone(),
                default_value: default_value.clone(),
                tooltip: tooltip.clone(),
                options: options.clone().unwrap_or_default(),
                da: da.clone(),
                alignment: FieldAlignment::from_q(alignment.unwrap_or(0)),
                widgets,
            });
        }
    } else {
        let next_inherited = Inherited {
            ft: field_type,
            flags: Some(flags),
            value,
            default_value,
            tooltip,
            da,
            alignment,
            options,
        };
        let mut next_ancestors = ancestors.to_vec();
        if let Some(id) = id {
            next_ancestors.push(id);
        }
        for kid in &field_kids {
            walk_fields(
                doc,
                kid,
                &full_name,
                &next_inherited,
                id,
                &next_ancestors,
                widget_pages,
                out,
                visited,
                depth + 1,
            );
        }
    }
}

/// Every terminal field of the document's interactive form.
pub(crate) fn collect_fields(doc: &lopdf::Document) -> Vec<FieldEntry> {
    let mut out = Vec::new();
    let Some(catalog_id) = catalog_id(doc) else {
        return out;
    };
    let Some(acroform) = doc
        .get_dictionary(catalog_id)
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok().cloned())
        .and_then(|object| resolved_dict_owned(doc, &object))
    else {
        return out;
    };
    let Some(fields) = acroform
        .get(b"Fields")
        .ok()
        .and_then(|object| resolved_array_owned(doc, object))
    else {
        return out;
    };
    let pages = widget_pages(doc);
    let mut visited: HashSet<ObjectId> = HashSet::new();
    for field in &fields {
        walk_fields(
            doc,
            field,
            "",
            &Inherited::default(),
            None,
            &[],
            &pages,
            &mut out,
            &mut visited,
            0,
        );
    }
    out
}

/// XFA packet information of the interactive form.
pub(crate) fn xfa_info(doc: &lopdf::Document) -> XfaInfo {
    let Some(catalog_id) = catalog_id(doc) else {
        return XfaInfo::default();
    };
    let Some(acroform) = doc
        .get_dictionary(catalog_id)
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok().cloned())
        .and_then(|object| resolved_dict_owned(doc, &object))
    else {
        return XfaInfo::default();
    };
    let Some(xfa) = acroform.get(b"XFA").ok().cloned() else {
        return XfaInfo::default();
    };
    let resolved = resolve(doc, &xfa);
    match resolved {
        Some(Object::Array(items)) => {
            let mut packets = Vec::new();
            let mut index = 0;
            while index + 1 < items.len() {
                if let Some(packet) = text_value(doc, &items[index]) {
                    packets.push(packet);
                }
                index += 2;
            }
            XfaInfo {
                present: true,
                packet_count: packets.len(),
                packets,
            }
        }
        Some(Object::Stream(_)) => XfaInfo {
            present: true,
            packet_count: 1,
            packets: vec!["xfa".to_owned()],
        },
        _ => XfaInfo {
            present: true,
            packet_count: 0,
            packets: Vec::new(),
        },
    }
}

/// Every machine value of a raw `/V`-style object.
pub(crate) fn value_strings(doc: &lopdf::Document, object: Option<&Object>) -> Vec<String> {
    fn push(doc: &lopdf::Document, object: &Object, out: &mut Vec<String>, depth: usize) {
        if depth > 8 {
            return;
        }
        let resolved = resolve(doc, object).unwrap_or(object);
        match resolved {
            Object::Array(items) => {
                for item in items {
                    push(doc, item, out, depth + 1);
                }
            }
            other => {
                if let Some(text) = text_value(doc, other) {
                    out.push(text);
                }
            }
        }
    }
    let mut out = Vec::new();
    if let Some(object) = object {
        push(doc, object, &mut out, 0);
    }
    out
}

/// Display text of `/Opt` entries (choice display labels preferred).
fn option_texts(doc: &lopdf::Document, options: &[Object]) -> Vec<String> {
    let mut out = Vec::new();
    for option in options {
        let resolved = resolve(doc, option).unwrap_or(option);
        let text = match resolved {
            Object::Array(items) => items.last().and_then(|item| text_value(doc, item)),
            other => text_value(doc, other),
        };
        if let Some(text) = text {
            out.push(text);
        }
    }
    out
}

/// Unique on-state names of a field's widgets.
fn button_states(doc: &lopdf::Document, entry: &FieldEntry) -> Vec<ButtonState> {
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut out = Vec::new();
    for widget in &entry.widgets {
        let Some(id) = widget.id else { continue };
        let Ok(dict) = doc.get_dictionary(id) else {
            continue;
        };
        if let Some(state) = widget_on_state(doc, dict) {
            if seen.insert(state.raw.clone()) {
                out.push(state);
            }
        }
    }
    if out.is_empty() {
        for option in option_texts(doc, &entry.options) {
            let raw = pdf_name_bytes(&option);
            if seen.insert(raw.clone()) {
                out.push(ButtonState { raw, text: option });
            }
        }
    }
    out
}

fn is_off_value(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.is_empty() || matches!(lower.as_str(), "off" | "false" | "no" | "0" | "none")
}

fn is_on_value(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "on" | "true" | "yes" | "1" | "checked")
}

fn field_info(
    doc: &lopdf::Document,
    entry: &FieldEntry,
    tab_index: Option<usize>,
) -> AcroFieldInfo {
    let values = value_strings(doc, entry.value.as_ref());
    let options = match entry.kind {
        AcroFieldKind::RadioGroup | AcroFieldKind::CheckBox => button_states(doc, entry)
            .into_iter()
            .map(|state| state.text)
            .collect(),
        _ => option_texts(doc, &entry.options),
    };
    let rect = entry.widgets.iter().find_map(|widget| {
        let id = widget.id?;
        let dict = doc.get_dictionary(id).ok()?;
        widget_rect(doc, dict)
    });
    AcroFieldInfo {
        name: entry.name.clone(),
        kind: entry.kind,
        value: values.first().cloned(),
        values,
        default_value: value_strings(doc, entry.default_value.as_ref())
            .into_iter()
            .next(),
        tooltip: entry.tooltip.clone(),
        read_only: entry.flags & FLAG_READ_ONLY != 0,
        required: entry.flags & FLAG_REQUIRED != 0,
        multiline: entry.flags & FLAG_MULTILINE != 0,
        page_numbers: entry.page_numbers(),
        rect,
        widget_count: entry.widgets.len(),
        options,
        tab_index,
    }
}

/// Page tab orders: widget order of each page, mapped to field names.
fn page_tab_orders(doc: &lopdf::Document, entries: &[FieldEntry]) -> Vec<PageTabOrder> {
    let mut widget_to_name: HashMap<ObjectId, &str> = HashMap::new();
    for entry in entries {
        for widget in &entry.widgets {
            if let Some(id) = widget.id {
                widget_to_name.entry(id).or_insert(entry.name.as_str());
            }
        }
    }
    let mut out = Vec::new();
    for (page_number, page_id) in doc.get_pages() {
        let mut names: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for widget in annot_ref_ids(doc, page_id) {
            if let Some(name) = widget_to_name.get(&widget) {
                if seen.insert((*name).to_owned()) {
                    names.push((*name).to_owned());
                }
            }
        }
        out.push(PageTabOrder {
            page_number,
            field_names: names,
        });
    }
    out
}

impl Document {
    /// Inspect the interactive form: fields with types and properties,
    /// per-page and document tab order, XFA status, and warnings.
    ///
    /// Never fails: unreadable structure degrades to what could be read.
    #[must_use]
    pub fn acroform_report(&self) -> AcroFormReport {
        let doc = &self.inner;
        let entries = collect_fields(doc);
        let xfa = xfa_info(doc);
        let mut warnings: Vec<String> = Vec::new();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for entry in &entries {
            *counts.entry(entry.name.as_str()).or_insert(0) += 1;
        }
        let mut duplicated: Vec<&str> = counts
            .iter()
            .filter(|(_, count)| **count > 1)
            .map(|(name, _)| *name)
            .collect();
        duplicated.sort_unstable();
        for name in duplicated {
            warnings.push(format!(
                "field name '{name}' is duplicated; resolve the collision before filling it"
            ));
        }
        if entries
            .iter()
            .any(|entry| entry.widgets.iter().any(|w| w.page_number.is_none()))
        {
            warnings.push(
                "some widgets are not attached to a page; their tab position is unknown".to_owned(),
            );
        }
        if xfa.present {
            warnings.push(format!(
                "the document carries XFA form data ({} packet(s)); it is preserved untouched and only AcroForm fields can be edited",
                xfa.packet_count
            ));
        }
        let need_appearances = catalog_id(doc)
            .and_then(|id| doc.get_dictionary(id).ok())
            .and_then(|catalog| catalog.get(b"AcroForm").ok().cloned())
            .and_then(|object| resolved_dict_owned(doc, &object))
            .and_then(|form| {
                form.get(b"NeedAppearances")
                    .ok()
                    .and_then(|o| o.as_bool().ok())
            })
            .unwrap_or(false);

        let mut document_tab_order: Vec<String> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for entry in &entries {
            if seen.insert(entry.name.as_str()) {
                document_tab_order.push(entry.name.clone());
            }
        }
        let tab_positions: HashMap<&str, usize> = document_tab_order
            .iter()
            .enumerate()
            .map(|(index, name)| (name.as_str(), index))
            .collect();
        let fields: Vec<AcroFieldInfo> = entries
            .iter()
            .map(|entry| field_info(doc, entry, tab_positions.get(entry.name.as_str()).copied()))
            .collect();
        AcroFormReport {
            has_acroform: catalog_id(doc)
                .and_then(|id| doc.get_dictionary(id).ok())
                .is_some_and(|catalog| catalog.has(b"AcroForm")),
            need_appearances,
            xfa,
            signature_fields: fields
                .iter()
                .filter(|field| field.kind == AcroFieldKind::Signature)
                .count(),
            push_buttons: fields
                .iter()
                .filter(|field| field.kind == AcroFieldKind::PushButton)
                .count(),
            fields,
            document_tab_order,
            page_tab_orders: page_tab_orders(doc, &entries),
            warnings,
        }
    }

    /// Fill one value-bearing field.
    ///
    /// `values` holds the text for a text/combo field, the state name for a
    /// checkbox or radio group, and one or more selections for a choice
    /// field (several only when it allows multi-select). An empty slice
    /// clears the value.
    ///
    /// # Errors
    /// Usage errors for unknown or duplicated names, wrong value counts,
    /// values outside the declared options, and attempts to fill a push
    /// button; unsupported-input category for signature fields and XFA-only
    /// forms.
    pub fn fill_form_field(&mut self, name: &str, values: &[String]) -> Result<FormFieldChange> {
        let xfa = xfa_info(&self.inner);
        let entries = collect_fields(&self.inner);
        if xfa.present && entries.is_empty() {
            return Err(unsupported(
                "this document's form is XFA-based; XFA form data is preserved untouched and cannot be filled as AcroForm fields",
            ));
        }
        let entry = find_field(&entries, name)?.clone();
        let mut warnings: Vec<String> = Vec::new();
        if xfa.present {
            warnings.push(
                "XFA form data is present and was preserved untouched; viewers that prefer XFA may not show the AcroForm value"
                    .to_owned(),
            );
        }
        let node_id = entry.node_id.ok_or_else(|| {
            unsupported(format!(
                "field '{name}' is not an indirect object and cannot be updated"
            ))
        })?;
        match entry.kind {
            AcroFieldKind::PushButton => {
                return Err(usage(format!(
                    "'{name}' is a push button: it carries a declared action, not a fillable value"
                )));
            }
            AcroFieldKind::Signature => {
                return Err(unsupported(format!(
                    "'{name}' is a signature field; signing is not available in this build (the signing workflow is a separate feature)"
                )));
            }
            AcroFieldKind::Unknown => {
                return Err(unsupported(format!(
                    "field '{name}' has no recognised field type and cannot be filled"
                )));
            }
            _ => {}
        }
        let acroform = ensure_acroform(&mut self.inner)?;
        let font = ensure_form_font(&mut self.inner, acroform)?;
        apply_field_value(&mut self.inner, &entry, node_id, values)?;
        let mut refreshed = entry.clone();
        refreshed.value = read_field_value(&self.inner, node_id);
        let appearance_warnings = regenerate_appearances(&mut self.inner, &refreshed, font)?;
        warnings.extend(appearance_warnings);
        self.touch();
        Ok(FormFieldChange {
            name: entry.name,
            kind: entry.kind,
            value: value_strings(&self.inner, refreshed.value.as_ref())
                .into_iter()
                .next(),
            warnings,
        })
    }
}

/// Find exactly one field by name.
pub(crate) fn find_field<'a>(entries: &'a [FieldEntry], name: &str) -> Result<&'a FieldEntry> {
    let mut found: Option<&FieldEntry> = None;
    let mut count = 0_usize;
    for entry in entries {
        if entry.name == name {
            count += 1;
            found = Some(entry);
        }
    }
    match (count, found) {
        (0, _) => Err(usage(format!("form field '{name}' does not exist"))),
        (1, Some(entry)) => Ok(entry),
        _ => Err(usage(format!(
            "form field name '{name}' is duplicated in this document; resolve the duplicates first"
        ))),
    }
}

fn read_field_value(doc: &lopdf::Document, node_id: ObjectId) -> Option<Object> {
    doc.get_dictionary(node_id)
        .ok()
        .and_then(|dict| dict.get(b"V").ok().cloned())
}

fn set_field_value(
    doc: &mut lopdf::Document,
    node_id: ObjectId,
    value: Option<Object>,
) -> Result<()> {
    let dict = doc
        .get_dictionary_mut(node_id)
        .map_err(|_| unsupported("the form field dictionary cannot be updated"))?;
    match value {
        Some(value) => dict.set(b"V", value),
        None => {
            dict.remove(b"V");
        }
    }
    Ok(())
}

fn scalar_value(values: &[String], name: &str) -> Result<String> {
    match values {
        [] => Ok(String::new()),
        [one] => Ok(one.clone()),
        _ => Err(usage(format!(
            "field '{name}' takes one value, got {}; use a multi-select list field for several",
            values.len()
        ))),
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "one match arm per field type keeps the value rules together"
)]
fn apply_field_value(
    doc: &mut lopdf::Document,
    entry: &FieldEntry,
    node_id: ObjectId,
    values: &[String],
) -> Result<()> {
    match entry.kind {
        AcroFieldKind::Text | AcroFieldKind::ComboBox => {
            let value = scalar_value(values, &entry.name)?;
            if entry.kind == AcroFieldKind::ComboBox && entry.flags & FLAG_EDIT == 0 {
                let options = option_texts(doc, &entry.options);
                if !options.is_empty() && !value.is_empty() && !options.contains(&value) {
                    return Err(usage(format!(
                        "field '{}' does not offer '{value}'; options: {}",
                        entry.name,
                        options.join(", ")
                    )));
                }
            }
            let object = if value.is_empty() {
                None
            } else {
                Some(text_object(&value))
            };
            set_field_value(doc, node_id, object)
        }
        AcroFieldKind::ListBox => {
            if values.len() > 1 && entry.flags & FLAG_MULTI_SELECT == 0 {
                return Err(usage(format!(
                    "field '{}' does not allow multiple selections",
                    entry.name
                )));
            }
            let options = option_texts(doc, &entry.options);
            for value in values {
                if !options.is_empty() && !options.contains(value) {
                    return Err(usage(format!(
                        "field '{}' does not offer '{value}'; options: {}",
                        entry.name,
                        options.join(", ")
                    )));
                }
            }
            let object = match values {
                [] => None,
                [one] => Some(text_object(one)),
                many => Some(Object::Array(
                    many.iter().map(|value| text_object(value)).collect(),
                )),
            };
            set_field_value(doc, node_id, object)
        }
        AcroFieldKind::CheckBox => {
            let value = scalar_value(values, &entry.name)?;
            let states = button_states(doc, entry);
            let on = states.first().cloned().unwrap_or_else(|| ButtonState {
                raw: b"Yes".to_vec(),
                text: "Yes".to_owned(),
            });
            let target: Option<ButtonState> = if is_off_value(&value) {
                None
            } else if is_on_value(&value) {
                Some(on.clone())
            } else {
                Some(
                    states
                        .iter()
                        .find(|state| state.text == value)
                        .cloned()
                        .or_else(|| {
                            if states.is_empty() {
                                Some(ButtonState {
                                    raw: pdf_name_bytes(&value),
                                    text: value.clone(),
                                })
                            } else {
                                None
                            }
                        })
                        .ok_or_else(|| {
                            usage(format!(
                                "field '{}' has no state '{value}'; states: {}",
                                entry.name,
                                states
                                    .iter()
                                    .map(|state| state.text.clone())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                        })?,
                )
            };
            let raw = target.as_ref().map(|state| state.raw.clone());
            set_field_value(
                doc,
                node_id,
                Some(match &raw {
                    Some(raw) => Object::Name(raw.clone()),
                    None => pdf_name("Off"),
                }),
            )?;
            for widget in &entry.widgets {
                if let Some(id) = widget.id {
                    set_widget_state(doc, id, raw.as_deref().unwrap_or(b"Off"))?;
                }
            }
            Ok(())
        }
        AcroFieldKind::RadioGroup => {
            let value = scalar_value(values, &entry.name)?;
            let states = button_states(doc, entry);
            if value.is_empty() || is_off_value(&value) {
                set_field_value(doc, node_id, Some(pdf_name("Off")))?;
                for widget in &entry.widgets {
                    if let Some(id) = widget.id {
                        set_widget_state(doc, id, b"Off")?;
                    }
                }
                return Ok(());
            }
            let target = states
                .iter()
                .find(|state| state.text == value)
                .cloned()
                .ok_or_else(|| {
                    usage(format!(
                        "field '{}' has no radio option '{value}'; options: {}",
                        entry.name,
                        states
                            .iter()
                            .map(|state| state.text.clone())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })?;
            set_field_value(doc, node_id, Some(Object::Name(target.raw.clone())))?;
            for widget in &entry.widgets {
                let Some(id) = widget.id else { continue };
                let Ok(dict) = doc.get_dictionary(id) else {
                    continue;
                };
                let state = widget_on_state(doc, dict);
                let raw = state
                    .filter(|state| state.text == target.text)
                    .map_or_else(|| b"Off".to_vec(), |state| state.raw);
                set_widget_state(doc, id, &raw)?;
            }
            Ok(())
        }
        AcroFieldKind::PushButton | AcroFieldKind::Signature | AcroFieldKind::Unknown => {
            Err(unsupported(format!(
                "field '{}' cannot be filled with a value",
                entry.name
            )))
        }
    }
}

fn is_checkbox_on(doc: &lopdf::Document, entry: &FieldEntry, on: &ButtonState) -> bool {
    let values = value_strings(doc, entry.value.as_ref());
    values
        .iter()
        .any(|value| value == &on.text || (!is_off_value(value) && is_on_value(value)))
}

/// Regenerate the appearance streams of every widget of `entry`.
#[allow(
    clippy::too_many_lines,
    reason = "one match arm per field type keeps appearance rules together"
)]
pub(crate) fn regenerate_appearances(
    doc: &mut lopdf::Document,
    entry: &FieldEntry,
    font: ObjectId,
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let da = parse_da(entry.da.as_deref());
    let values = value_strings(doc, entry.value.as_ref());
    let options = option_texts(doc, &entry.options);
    for (index, widget) in entry.widgets.iter().enumerate() {
        let Some(id) = widget.id else {
            warnings.push(format!(
                "widget {index} of field '{}' is a direct object; its appearance was not regenerated",
                entry.name
            ));
            continue;
        };
        let Ok(widget_dict) = doc.get_dictionary(id).cloned() else {
            continue;
        };
        let Some(rect) = widget_rect(doc, &widget_dict) else {
            warnings.push(format!(
                "widget {index} of field '{}' has no usable rectangle; its appearance was not regenerated",
                entry.name
            ));
            continue;
        };
        let size = da.font_size;
        let color = da.color;
        match entry.kind {
            AcroFieldKind::Text => {
                let text = values.first().cloned().unwrap_or_default();
                let content = text_content(
                    rect,
                    &text,
                    size,
                    color,
                    entry.alignment,
                    entry.flags & FLAG_MULTILINE != 0,
                );
                let stream =
                    appearance_stream(doc, rect.width(), rect.height(), Some(font), content)?;
                set_normal_appearance(doc, id, Object::Reference(stream))?;
            }
            AcroFieldKind::ComboBox => {
                let text = values.first().cloned().unwrap_or_default();
                let content = combo_content(rect, &text, size, color, entry.alignment);
                let stream =
                    appearance_stream(doc, rect.width(), rect.height(), Some(font), content)?;
                set_normal_appearance(doc, id, Object::Reference(stream))?;
            }
            AcroFieldKind::ListBox => {
                let content = list_content(rect, &options, &values, size, color);
                let stream =
                    appearance_stream(doc, rect.width(), rect.height(), Some(font), content)?;
                set_normal_appearance(doc, id, Object::Reference(stream))?;
            }
            AcroFieldKind::CheckBox => {
                let on = widget_on_state(doc, &widget_dict).unwrap_or(ButtonState {
                    raw: b"Yes".to_vec(),
                    text: "Yes".to_owned(),
                });
                let selected = is_checkbox_on(doc, entry, &on);
                let on_stream = appearance_stream(
                    doc,
                    rect.width(),
                    rect.height(),
                    None,
                    check_content(rect, true),
                )?;
                let off_stream = appearance_stream(
                    doc,
                    rect.width(),
                    rect.height(),
                    None,
                    check_content(rect, false),
                )?;
                let mut states = Dictionary::new();
                states.set(on.raw.clone(), Object::Reference(on_stream));
                states.set(b"Off", Object::Reference(off_stream));
                set_normal_appearance(doc, id, Object::Dictionary(states))?;
                set_widget_state(doc, id, if selected { &on.raw } else { b"Off" })?;
            }
            AcroFieldKind::RadioGroup => {
                let on = widget_on_state(doc, &widget_dict).unwrap_or_else(|| {
                    let text = options
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| format!("Option {}", index + 1));
                    ButtonState {
                        raw: pdf_name_bytes(&text),
                        text,
                    }
                });
                let selected = values.iter().any(|value| value == &on.text);
                let on_stream = appearance_stream(
                    doc,
                    rect.width(),
                    rect.height(),
                    None,
                    radio_content(rect, true),
                )?;
                let off_stream = appearance_stream(
                    doc,
                    rect.width(),
                    rect.height(),
                    None,
                    radio_content(rect, false),
                )?;
                let mut states = Dictionary::new();
                states.set(on.raw.clone(), Object::Reference(on_stream));
                states.set(b"Off", Object::Reference(off_stream));
                set_normal_appearance(doc, id, Object::Dictionary(states))?;
                set_widget_state(doc, id, if selected { &on.raw } else { b"Off" })?;
            }
            AcroFieldKind::PushButton => {
                let caption = widget_dict
                    .get(b"MK")
                    .ok()
                    .and_then(|mk| resolved_dict_owned(doc, mk))
                    .and_then(|mk| mk.get(b"CA").ok().and_then(|o| text_value(doc, o)))
                    .unwrap_or_default();
                let content = push_button_content(rect, &caption);
                let stream =
                    appearance_stream(doc, rect.width(), rect.height(), Some(font), content)?;
                set_normal_appearance(doc, id, Object::Reference(stream))?;
            }
            AcroFieldKind::Signature => {
                let content = signature_content(rect, "Signature");
                let stream =
                    appearance_stream(doc, rect.width(), rect.height(), Some(font), content)?;
                set_normal_appearance(doc, id, Object::Reference(stream))?;
            }
            AcroFieldKind::Unknown => {
                warnings.push(format!(
                    "field '{}' has no recognised type; its appearance was not regenerated",
                    entry.name
                ));
            }
        }
    }
    Ok(warnings)
}

// ---------------------------------------------------------------------------
// Field-tree containers
// ---------------------------------------------------------------------------

/// Where field entries live: the form's `/Fields` array or a node's `/Kids`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Container {
    /// `/AcroForm /Fields` of the given form dictionary.
    Root(ObjectId),
    /// `/Kids` of the given field node.
    Kids(ObjectId),
}

/// Read a container as an owned object list.
pub(crate) fn read_container(doc: &lopdf::Document, container: Container) -> Vec<Object> {
    let array = match container {
        Container::Root(acroform) => doc
            .get_dictionary(acroform)
            .ok()
            .and_then(|dict| dict.get(b"Fields").ok()),
        Container::Kids(node) => doc
            .get_dictionary(node)
            .ok()
            .and_then(|dict| dict.get(b"Kids").ok()),
    };
    array
        .and_then(|object| resolved_array_owned(doc, object))
        .unwrap_or_default()
}

/// Write a container's object list back.
pub(crate) fn write_container(
    doc: &mut lopdf::Document,
    container: Container,
    items: Vec<Object>,
) -> Result<()> {
    match container {
        Container::Root(acroform) => {
            let dict = doc
                .get_dictionary_mut(acroform)
                .map_err(|_| unsupported("the interactive form dictionary cannot be updated"))?;
            dict.set(b"Fields", Object::Array(items));
        }
        Container::Kids(node) => {
            let dict = doc
                .get_dictionary_mut(node)
                .map_err(|_| unsupported("a form field dictionary cannot be updated"))?;
            if items.is_empty() {
                dict.remove(b"Kids");
            } else {
                dict.set(b"Kids", Object::Array(items));
            }
        }
    }
    Ok(())
}

fn remove_id_from_container(
    doc: &mut lopdf::Document,
    container: Container,
    id: ObjectId,
) -> Result<bool> {
    let mut items = read_container(doc, container);
    let before = items.len();
    items.retain(|item| item.as_reference().ok() != Some(id));
    let removed = items.len() != before;
    if removed {
        write_container(doc, container, items)?;
    }
    Ok(removed)
}

/// Remove every reference to `id` from the field tree; returns whether one
/// was found.
pub(crate) fn remove_field_reference(
    doc: &mut lopdf::Document,
    acroform: ObjectId,
    id: ObjectId,
) -> Result<bool> {
    if remove_id_from_container(doc, Container::Root(acroform), id)? {
        return Ok(true);
    }
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut stack: Vec<ObjectId> = read_container(doc, Container::Root(acroform))
        .iter()
        .filter_map(|item| item.as_reference().ok())
        .collect();
    while let Some(node) = stack.pop() {
        if !visited.insert(node) {
            continue;
        }
        if remove_id_from_container(doc, Container::Kids(node), id)? {
            return Ok(true);
        }
        stack.extend(
            read_container(doc, Container::Kids(node))
                .iter()
                .filter_map(|item| item.as_reference().ok()),
        );
    }
    Ok(false)
}

fn node_is_empty_field(doc: &lopdf::Document, id: ObjectId) -> bool {
    doc.get_dictionary(id)
        .map(|dict| !dict.has(b"Kids") || read_container(doc, Container::Kids(id)).is_empty())
        .unwrap_or(false)
}

fn cleanup_empty_ancestors(
    doc: &mut lopdf::Document,
    acroform: ObjectId,
    ancestors: &[ObjectId],
) -> Result<()> {
    for ancestor in ancestors.iter().rev() {
        if node_is_empty_field(doc, *ancestor) {
            let _ = remove_field_reference(doc, acroform, *ancestor)?;
            doc.objects.remove(ancestor);
        } else {
            break;
        }
    }
    Ok(())
}

/// Insert a field node under the dot-joined `full_name` path, creating
/// intermediate field nodes when needed.
pub(crate) fn insert_field_in_tree(
    doc: &mut lopdf::Document,
    acroform: ObjectId,
    full_name: &str,
    field_id: ObjectId,
) -> Result<()> {
    let segments: Vec<&str> = full_name.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err(usage("field name must not be empty"));
    }
    let mut container = Container::Root(acroform);
    for (position, segment) in segments.iter().enumerate() {
        let last = position + 1 == segments.len();
        let items = read_container(doc, container);
        let existing = items.iter().find_map(|item| {
            let id = item.as_reference().ok()?;
            let dict = doc.get_dictionary(id).ok()?;
            let own = dict.get(b"T").ok().and_then(|o| text_value(doc, o));
            (own.as_deref() == Some(*segment)).then_some(id)
        });
        if last {
            if let Some(existing) = existing {
                return Err(usage(format!(
                    "a form field named '{full_name}' already exists (object {existing:?})"
                )));
            }
            let mut items = items;
            items.push(Object::Reference(field_id));
            write_container(doc, container, items)?;
            return Ok(());
        }
        let next = if let Some(id) = existing {
            id
        } else {
            let mut dict = Dictionary::new();
            dict.set(b"T", text_object(segment));
            dict.set(b"Kids", Object::Array(Vec::new()));
            let id = crate::document::add_object_checked(doc, Object::Dictionary(dict))?;
            let mut items = items;
            items.push(Object::Reference(id));
            write_container(doc, container, items)?;
            id
        };
        container = Container::Kids(next);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Creation
// ---------------------------------------------------------------------------

fn validate_new_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(usage("field name must not be empty"));
    }
    if name.starts_with('.') || name.ends_with('.') || name.split('.').any(str::is_empty) {
        return Err(usage(format!(
            "field name '{name}' must be dot-joined non-empty segments"
        )));
    }
    Ok(())
}

fn flags_for(spec: &NewAcroField) -> i64 {
    let mut flags = 0;
    if spec.read_only {
        flags |= FLAG_READ_ONLY;
    }
    if spec.required {
        flags |= FLAG_REQUIRED;
    }
    match spec.kind {
        AcroFieldKind::Text if spec.multiline => flags |= FLAG_MULTILINE,
        AcroFieldKind::RadioGroup => flags |= FLAG_RADIO,
        AcroFieldKind::PushButton => flags |= FLAG_PUSH_BUTTON,
        AcroFieldKind::ComboBox => flags |= FLAG_COMBO,
        AcroFieldKind::ListBox if spec.multi_select => flags |= FLAG_MULTI_SELECT,
        _ => {}
    }
    flags
}

fn field_type_name(kind: AcroFieldKind) -> &'static str {
    match kind {
        AcroFieldKind::Text => "Tx",
        AcroFieldKind::CheckBox | AcroFieldKind::RadioGroup | AcroFieldKind::PushButton => "Btn",
        AcroFieldKind::ComboBox | AcroFieldKind::ListBox => "Ch",
        AcroFieldKind::Signature => "Sig",
        AcroFieldKind::Unknown => "",
    }
}

fn da_text(spec: &NewAcroField) -> String {
    let size = spec.font_size.unwrap_or(0.0);
    let color = spec.color.unwrap_or([0.0, 0.0, 0.0]);
    format!(
        "/Helv {} Tf {} {} {} rg",
        crate::form_appearance::number_text(size.max(0.0)),
        crate::form_appearance::number_text(color[0].clamp(0.0, 1.0)),
        crate::form_appearance::number_text(color[1].clamp(0.0, 1.0)),
        crate::form_appearance::number_text(color[2].clamp(0.0, 1.0)),
    )
}

fn push_action_object(doc: &lopdf::Document, action: &PushButtonAction) -> Result<Object> {
    let mut dict = Dictionary::new();
    match action {
        PushButtonAction::Uri(uri) => {
            dict.set(b"S", pdf_name("URI"));
            dict.set(b"URI", text_object(uri));
        }
        PushButtonAction::GoToPage(page) => {
            let page_id =
                doc.get_pages().get(page).copied().ok_or_else(|| {
                    usage(format!("push-button target page {page} is out of range"))
                })?;
            dict.set(b"S", pdf_name("GoTo"));
            dict.set(
                b"D",
                Object::Array(vec![Object::Reference(page_id), pdf_name("Fit")]),
            );
        }
    }
    Ok(Object::Dictionary(dict))
}

/// Attach a widget to a page's `/Annots` array.
pub(crate) fn attach_widget(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    widget: ObjectId,
) -> Result<()> {
    let existing = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Annots").ok().cloned());
    match existing {
        Some(Object::Reference(array_id)) => {
            let object = doc
                .get_object_mut(array_id)
                .map_err(|_| unsupported("the page annotation array cannot be updated"))?;
            let array = object
                .as_array_mut()
                .map_err(|_| unsupported("the page annotation entry is not an array"))?;
            array.push(Object::Reference(widget));
        }
        Some(Object::Array(mut items)) => {
            items.push(Object::Reference(widget));
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Annots", Object::Array(items));
            }
        }
        _ => {
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Annots", Object::Array(vec![Object::Reference(widget)]));
            }
        }
    }
    Ok(())
}

impl Document {
    /// Create a new field on a page.
    ///
    /// Push buttons are created with their declared action and caption
    /// (never a value); signature fields are created unsigned and reported
    /// as needing the signing workflow; radio groups create one widget per
    /// option stacked inside the rectangle.
    ///
    /// # Errors
    /// Usage errors for an empty or duplicate name, a missing/invalid
    /// rectangle, an out-of-range page, or a value on a push button or
    /// signature field; XFA-only documents are refused with the documented
    /// limitation message.
    #[allow(
        clippy::too_many_lines,
        reason = "linear validation, object construction, and insertion"
    )]
    pub fn create_form_field(&mut self, spec: &NewAcroField) -> Result<FormFieldChange> {
        let name = spec.name.trim();
        validate_new_name(name)?;
        if spec.kind == AcroFieldKind::Unknown {
            return Err(usage(
                "choose a field type: text, checkbox, radio, combo, list, pushbutton, or signature",
            ));
        }
        let rect = spec
            .rect
            .ok_or_else(|| usage("field rectangle is required (x1,y1,x2,y2 in points)"))?;
        let rect = checked_rect(rect.x1, rect.y1, rect.x2, rect.y2).ok_or_else(|| {
            usage("field rectangle must be finite with a positive width and height")
        })?;
        self.require_in_range(&[spec.page_number], "form create")?;
        if matches!(
            spec.kind,
            AcroFieldKind::PushButton | AcroFieldKind::Signature
        ) && (spec.value.is_some() || spec.default_value.is_some())
        {
            return Err(usage(
                "push buttons and signature fields do not carry fill values; configure their action instead",
            ));
        }
        let xfa = xfa_info(&self.inner);
        let entries = collect_fields(&self.inner);
        if xfa.present && entries.is_empty() {
            return Err(unsupported(
                "this document's form is XFA-based; XFA form data is preserved untouched and fields cannot be created as AcroForm fields",
            ));
        }
        if entries.iter().any(|entry| entry.name == name) {
            return Err(usage(format!("a form field named '{name}' already exists")));
        }
        let page_id = self
            .inner
            .get_pages()
            .get(&spec.page_number)
            .copied()
            .ok_or_else(|| usage(format!("page {} is out of range", spec.page_number)))?;
        let acroform = ensure_acroform(&mut self.inner)?;
        let font = ensure_form_font(&mut self.inner, acroform)?;
        let segments: Vec<&str> = name.split('.').collect();
        let leaf = segments.last().copied().unwrap_or(name);
        let flags = flags_for(spec);
        let ft = field_type_name(spec.kind);
        let da = da_text(spec);

        let (field_id, widget_ids) = if spec.kind == AcroFieldKind::RadioGroup {
            {
                let mut options = spec.options.clone();
                if options.is_empty() {
                    options.push("Choice 1".to_owned());
                }
                let widget_count = options.len();
                let widget_height =
                    rect.height() / f64::from(u32::try_from(widget_count).unwrap_or(1));
                let mut widget_ids = Vec::with_capacity(widget_count);
                for index in 0..widget_count {
                    let offset = f64::from(u32::try_from(index).unwrap_or(0)) * widget_height;
                    let widget_rect = checked_rect(
                        rect.x1,
                        rect.y2 - offset - widget_height,
                        rect.x2,
                        rect.y2 - offset,
                    )
                    .unwrap_or(rect);
                    let mut widget = Dictionary::new();
                    widget.set(b"Type", pdf_name("Annot"));
                    widget.set(b"Subtype", pdf_name("Widget"));
                    widget.set(b"Rect", rect_object(widget_rect));
                    widget.set(b"F", Object::Integer(4));
                    widget.set(b"P", Object::Reference(page_id));
                    let id = crate::document::add_object_checked(
                        &mut self.inner,
                        Object::Dictionary(widget),
                    )?;
                    widget_ids.push(id);
                }
                let mut field = Dictionary::new();
                field.set(b"FT", pdf_name(ft));
                field.set(b"T", text_object(leaf));
                field.set(b"Ff", Object::Integer(flags));
                field.set(b"DA", Object::string_literal(da.as_str()));
                field.set(b"Q", Object::Integer(spec.alignment.as_q()));
                field.set(
                    b"Opt",
                    Object::Array(options.iter().map(|option| text_object(option)).collect()),
                );
                field.set(
                    b"Kids",
                    Object::Array(widget_ids.iter().map(|id| Object::Reference(*id)).collect()),
                );
                let field_id = crate::document::add_object_checked(
                    &mut self.inner,
                    Object::Dictionary(field),
                )?;
                for widget_id in &widget_ids {
                    if let Ok(widget) = self.inner.get_dictionary_mut(*widget_id) {
                        widget.set(b"Parent", Object::Reference(field_id));
                    }
                }
                (field_id, widget_ids)
            }
        } else {
            {
                let mut field = Dictionary::new();
                field.set(b"Type", pdf_name("Annot"));
                field.set(b"Subtype", pdf_name("Widget"));
                field.set(b"FT", pdf_name(ft));
                field.set(b"T", text_object(leaf));
                field.set(b"Rect", rect_object(rect));
                field.set(b"F", Object::Integer(4));
                field.set(b"P", Object::Reference(page_id));
                field.set(b"Ff", Object::Integer(flags));
                field.set(b"DA", Object::string_literal(da.as_str()));
                field.set(b"Q", Object::Integer(spec.alignment.as_q()));
                if let Some(tooltip) = &spec.tooltip {
                    field.set(b"TU", text_object(tooltip));
                }
                if let Some(value) = &spec.default_value {
                    field.set(b"DV", text_object(value));
                }
                if let Some(value) = &spec.value {
                    field.set(
                        b"V",
                        match spec.kind {
                            AcroFieldKind::CheckBox => pdf_name(value),
                            _ => text_object(value),
                        },
                    );
                }
                if !spec.options.is_empty() {
                    field.set(
                        b"Opt",
                        Object::Array(
                            spec.options
                                .iter()
                                .map(|option| text_object(option))
                                .collect(),
                        ),
                    );
                }
                if spec.kind == AcroFieldKind::PushButton {
                    let caption = spec
                        .button_caption
                        .clone()
                        .unwrap_or_else(|| "Button".to_owned());
                    let mut mk = Dictionary::new();
                    mk.set(b"CA", text_object(&caption));
                    field.set(b"MK", Object::Dictionary(mk));
                    if let Some(action) = &spec.push_action {
                        field.set(b"A", push_action_object(&self.inner, action)?);
                    }
                }
                let id = crate::document::add_object_checked(
                    &mut self.inner,
                    Object::Dictionary(field),
                )?;
                (id, vec![id])
            }
        };

        insert_field_in_tree(&mut self.inner, acroform, name, field_id)?;
        for widget in &widget_ids {
            attach_widget(&mut self.inner, page_id, *widget)?;
        }
        if spec.kind == AcroFieldKind::Signature {
            set_signature_flags(&mut self.inner, acroform)?;
        }
        let mut warnings: Vec<String> = Vec::new();
        if xfa.present {
            warnings.push(
                "XFA form data is present and was preserved untouched; viewers that prefer XFA may not show the new AcroForm field"
                    .to_owned(),
            );
        }
        if spec.kind == AcroFieldKind::Signature {
            warnings.push(
                "the signature field is unsigned; signing requires the signing workflow, which is not available in this build"
                    .to_owned(),
            );
        }
        let entries = collect_fields(&self.inner);
        let created = find_field(&entries, name)?.clone();
        warnings.extend(regenerate_appearances(&mut self.inner, &created, font)?);
        self.touch();
        Ok(FormFieldChange {
            name: created.name,
            kind: created.kind,
            value: value_strings(&self.inner, created.value.as_ref())
                .into_iter()
                .next(),
            warnings,
        })
    }
}

/// Set `/SigFlags` so viewers know the form carries signature fields.
fn set_signature_flags(doc: &mut lopdf::Document, acroform: ObjectId) -> Result<()> {
    let dict = doc
        .get_dictionary_mut(acroform)
        .map_err(|_| unsupported("the interactive form dictionary cannot be updated"))?;
    let current = dict
        .get(b"SigFlags")
        .ok()
        .and_then(|object| object.as_i64().ok())
        .unwrap_or(0);
    dict.set(b"SigFlags", Object::Integer(current | 1));
    Ok(())
}

// ---------------------------------------------------------------------------
// Edit, move/resize, delete
// ---------------------------------------------------------------------------

fn set_or_remove(
    doc: &mut lopdf::Document,
    id: ObjectId,
    key: &[u8],
    value: Option<Object>,
) -> Result<()> {
    let dict = doc
        .get_dictionary_mut(id)
        .map_err(|_| unsupported("the form field dictionary cannot be updated"))?;
    match value {
        Some(value) => dict.set(key.to_vec(), value),
        None => {
            dict.remove(key);
        }
    }
    Ok(())
}

/// Remove a widget id from every page annotation array.
fn detach_widget_everywhere(doc: &mut lopdf::Document, widget: ObjectId) -> bool {
    let mut detached = false;
    for page_id in page_ids(doc) {
        let existing = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|page| page.get(b"Annots").ok().cloned());
        match existing {
            Some(Object::Reference(array_id)) => {
                if let Ok(object) = doc.get_object_mut(array_id) {
                    if let Ok(array) = object.as_array_mut() {
                        let before = array.len();
                        array.retain(|item| item.as_reference().ok() != Some(widget));
                        detached |= array.len() != before;
                    }
                }
            }
            Some(Object::Array(mut items)) => {
                let before = items.len();
                items.retain(|item| item.as_reference().ok() != Some(widget));
                if items.len() != before {
                    detached = true;
                    if let Ok(page) = doc.get_dictionary_mut(page_id) {
                        page.set(b"Annots", Object::Array(items));
                    }
                }
            }
            _ => {}
        }
    }
    detached
}

fn move_widget_to_page(
    doc: &mut lopdf::Document,
    widget: ObjectId,
    page_number: u32,
) -> Result<()> {
    let page_id = doc
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or_else(|| usage(format!("page {page_number} is out of range")))?;
    let _detached = detach_widget_everywhere(doc, widget);
    attach_widget(doc, page_id, widget)?;
    if let Ok(dict) = doc.get_dictionary_mut(widget) {
        dict.set(b"P", Object::Reference(page_id));
    }
    Ok(())
}

fn rename_field(
    doc: &mut lopdf::Document,
    acroform: ObjectId,
    entry: &FieldEntry,
    new_name: &str,
) -> Result<()> {
    let node_id = entry
        .node_id
        .ok_or_else(|| unsupported("a direct field object cannot be renamed"))?;
    let container = match entry.parent_id {
        Some(parent) => Container::Kids(parent),
        None => Container::Root(acroform),
    };
    let _ = remove_id_from_container(doc, container, node_id)?;
    let leaf = new_name.rsplit('.').next().unwrap_or(new_name);
    if let Ok(dict) = doc.get_dictionary_mut(node_id) {
        dict.set(b"T", text_object(leaf));
    }
    insert_field_in_tree(doc, acroform, new_name, node_id)?;
    cleanup_empty_ancestors(doc, acroform, &entry.ancestors)?;
    Ok(())
}

/// Every object id reachable from a field node's `/Kids` tree.
fn descendant_ids(doc: &lopdf::Document, root: ObjectId) -> Vec<ObjectId> {
    let mut out = Vec::new();
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        out.push(id);
        let Ok(dict) = doc.get_dictionary(id) else {
            continue;
        };
        if let Ok(kids) = dict.get(b"Kids").and_then(|o| o.as_array()) {
            for kid in kids {
                if let Ok(kid_id) = kid.as_reference() {
                    stack.push(kid_id);
                }
            }
        }
    }
    out
}

impl Document {
    /// Edit properties of an existing field: name (reparenting), tooltip,
    /// default value, required/read-only flags, widget rectangle, page,
    /// font size, colour, alignment, multiline flag, and choice options.
    ///
    /// # Errors
    /// Usage errors for unknown/duplicate names, a rename collision, a
    /// rectangle/page change on a field with several widgets, or an empty
    /// edit; unsupported-input category when the field cannot be updated.
    #[allow(
        clippy::too_many_lines,
        reason = "one property block per editable attribute"
    )]
    pub fn edit_form_field(&mut self, name: &str, edit: &AcroFieldEdit) -> Result<FormFieldChange> {
        if edit.is_empty() {
            return Err(usage("no field changes were requested"));
        }
        let entries = collect_fields(&self.inner);
        let entry = find_field(&entries, name)?.clone();
        let node_id = entry.node_id.ok_or_else(|| {
            unsupported(format!(
                "field '{name}' is not an indirect object and cannot be edited"
            ))
        })?;
        let acroform = ensure_acroform(&mut self.inner)?;
        let font = ensure_form_font(&mut self.inner, acroform)?;
        let mut warnings: Vec<String> = Vec::new();
        let mut current_name = entry.name.clone();

        if let Some(new_name) = &edit.new_name {
            validate_new_name(new_name)?;
            if *new_name != current_name {
                if entries.iter().any(|other| other.name == *new_name) {
                    return Err(usage(format!(
                        "a form field named '{new_name}' already exists"
                    )));
                }
                rename_field(&mut self.inner, acroform, &entry, new_name)?;
                current_name.clone_from(new_name);
            }
        }
        if let Some(tooltip) = &edit.tooltip {
            let object = if tooltip.is_empty() {
                None
            } else {
                Some(text_object(tooltip))
            };
            set_or_remove(&mut self.inner, node_id, b"TU", object)?;
        }
        if let Some(default_value) = &edit.default_value {
            let object = if default_value.is_empty() {
                None
            } else {
                Some(text_object(default_value))
            };
            set_or_remove(&mut self.inner, node_id, b"DV", object)?;
        }
        if let Some(alignment) = edit.alignment {
            set_or_remove(
                &mut self.inner,
                node_id,
                b"Q",
                Some(Object::Integer(alignment.as_q())),
            )?;
        }
        if edit.required.is_some() || edit.read_only.is_some() || edit.multiline.is_some() {
            let mut flags = entry.flags;
            if let Some(required) = edit.required {
                flags = if required {
                    flags | FLAG_REQUIRED
                } else {
                    flags & !FLAG_REQUIRED
                };
            }
            if let Some(read_only) = edit.read_only {
                flags = if read_only {
                    flags | FLAG_READ_ONLY
                } else {
                    flags & !FLAG_READ_ONLY
                };
            }
            if let Some(multiline) = edit.multiline {
                flags = if multiline {
                    flags | FLAG_MULTILINE
                } else {
                    flags & !FLAG_MULTILINE
                };
            }
            set_or_remove(
                &mut self.inner,
                node_id,
                b"Ff",
                Some(Object::Integer(flags)),
            )?;
        }
        if let Some(options) = &edit.options {
            set_or_remove(
                &mut self.inner,
                node_id,
                b"Opt",
                Some(Object::Array(
                    options.iter().map(|option| text_object(option)).collect(),
                )),
            )?;
        }
        if let Some(action) = &edit.push_action {
            if entry.kind != AcroFieldKind::PushButton {
                return Err(usage("only push buttons carry a declared action"));
            }
            let object = push_action_object(&self.inner, action)?;
            set_or_remove(&mut self.inner, node_id, b"A", Some(object))?;
        }
        if let Some(caption) = &edit.caption {
            if entry.kind != AcroFieldKind::PushButton {
                return Err(usage("only push buttons have a caption"));
            }
            let mut mk = self
                .inner
                .get_dictionary(node_id)
                .ok()
                .and_then(|dict| dict.get(b"MK").ok().cloned())
                .and_then(|object| resolved_dict_owned(&self.inner, &object))
                .unwrap_or_default();
            mk.set(b"CA", text_object(caption));
            set_or_remove(
                &mut self.inner,
                node_id,
                b"MK",
                Some(Object::Dictionary(mk)),
            )?;
        }
        if edit.font_size.is_some() || edit.color.is_some() {
            let style = parse_da(entry.da.as_deref());
            let size = edit.font_size.unwrap_or(style.font_size);
            let color = edit.color.unwrap_or(style.color);
            let da = format!(
                "/Helv {} Tf {} {} {} rg",
                crate::form_appearance::number_text(size.max(0.0)),
                crate::form_appearance::number_text(color[0].clamp(0.0, 1.0)),
                crate::form_appearance::number_text(color[1].clamp(0.0, 1.0)),
                crate::form_appearance::number_text(color[2].clamp(0.0, 1.0)),
            );
            set_or_remove(
                &mut self.inner,
                node_id,
                b"DA",
                Some(Object::string_literal(da.as_str())),
            )?;
        }
        if let Some(rect) = edit.rect {
            let rect = checked_rect(rect.x1, rect.y1, rect.x2, rect.y2).ok_or_else(|| {
                usage("field rectangle must be finite with a positive width and height")
            })?;
            if entry.widgets.len() != 1 {
                return Err(usage(format!(
                    "field '{name}' has {} widgets; move/resize applies only to single-widget fields",
                    entry.widgets.len()
                )));
            }
            let widget = entry
                .widgets
                .first()
                .and_then(|widget| widget.id)
                .ok_or_else(|| unsupported("the widget is a direct object and cannot be moved"))?;
            if let Ok(dict) = self.inner.get_dictionary_mut(widget) {
                dict.set(b"Rect", rect_object(rect));
            }
        }
        if let Some(page_number) = edit.page_number {
            if entry.widgets.len() != 1 {
                return Err(usage(format!(
                    "field '{name}' has {} widgets; page moves apply only to single-widget fields",
                    entry.widgets.len()
                )));
            }
            self.require_in_range(&[page_number], "form edit")?;
            let widget = entry
                .widgets
                .first()
                .and_then(|widget| widget.id)
                .ok_or_else(|| unsupported("the widget is a direct object and cannot be moved"))?;
            move_widget_to_page(&mut self.inner, widget, page_number)?;
        }

        let entries = collect_fields(&self.inner);
        let mut updated = find_field(&entries, &current_name)?.clone();
        if let Some(alignment) = edit.alignment {
            updated.alignment = alignment;
        }
        if let Some(default_value) = &edit.default_value {
            updated.default_value = if default_value.is_empty() {
                None
            } else {
                Some(text_object(default_value))
            };
        }
        if let Some(tooltip) = &edit.tooltip {
            updated.tooltip = if tooltip.is_empty() {
                None
            } else {
                Some(tooltip.clone())
            };
        }
        warnings.extend(regenerate_appearances(&mut self.inner, &updated, font)?);
        self.touch();
        Ok(FormFieldChange {
            name: updated.name,
            kind: updated.kind,
            value: value_strings(&self.inner, updated.value.as_ref())
                .into_iter()
                .next(),
            warnings,
        })
    }

    /// Delete a field (and all of its widgets and descendant field nodes)
    /// without touching sibling fields.
    ///
    /// # Errors
    /// Usage errors for unknown or duplicated names; unsupported-input
    /// category when the field structure cannot be detached safely.
    pub fn delete_form_field(&mut self, name: &str) -> Result<FormFieldChange> {
        let entries = collect_fields(&self.inner);
        let entry = find_field(&entries, name)?.clone();
        let node_id = entry.node_id.ok_or_else(|| {
            unsupported(format!(
                "field '{name}' is not an indirect object and cannot be deleted"
            ))
        })?;
        let acroform = ensure_acroform(&mut self.inner)?;
        let removed_ids = descendant_ids(&self.inner, node_id);
        for widget in &entry.widgets {
            if let Some(id) = widget.id {
                let _detached = detach_widget_everywhere(&mut self.inner, id);
            }
        }
        for id in &removed_ids {
            let _detached = detach_widget_everywhere(&mut self.inner, *id);
        }
        let _ = remove_field_reference(&mut self.inner, acroform, node_id)?;
        cleanup_empty_ancestors(&mut self.inner, acroform, &entry.ancestors)?;
        for id in &removed_ids {
            self.inner.objects.remove(id);
        }
        self.inner.prune_objects();
        self.touch();
        Ok(FormFieldChange {
            name: entry.name,
            kind: entry.kind,
            value: None,
            warnings: Vec::new(),
        })
    }

    /// Reset fields to their default values (`/DV`): every field when
    /// `names` is empty, otherwise only the named subset. Fields without a
    /// default are cleared. Unselected fields are never touched.
    ///
    /// # Errors
    /// Unsupported-input category when a field cannot be updated. Unknown
    /// subset names are reported in the summary warnings.
    pub fn reset_form_fields(&mut self, names: &[String]) -> Result<FormOperationSummary> {
        let entries = collect_fields(&self.inner);
        let before = entries.len();
        let mut warnings: Vec<String> = Vec::new();
        let subset: Option<HashSet<&str>> = if names.is_empty() {
            None
        } else {
            Some(names.iter().map(String::as_str).collect())
        };
        if let Some(subset) = &subset {
            for name in subset {
                if !entries.iter().any(|entry| entry.name == *name) {
                    warnings.push(format!("field '{name}' is not present and was not reset"));
                }
            }
        }
        let selected: Vec<FieldEntry> = entries
            .iter()
            .filter(|entry| {
                subset
                    .as_ref()
                    .is_none_or(|set| set.contains(entry.name.as_str()))
            })
            .cloned()
            .collect();
        if selected.is_empty() {
            return Ok(FormOperationSummary {
                fields_before: before,
                fields_after: before,
                warnings,
                ..FormOperationSummary::default()
            });
        }
        let acroform = ensure_acroform(&mut self.inner)?;
        let font = ensure_form_font(&mut self.inner, acroform)?;
        for entry in &selected {
            let Some(node_id) = entry.node_id else {
                warnings.push(format!(
                    "field '{}' is a direct object and was not reset",
                    entry.name
                ));
                continue;
            };
            set_field_value(&mut self.inner, node_id, entry.default_value.clone())?;
            let mut refreshed = entry.clone();
            refreshed.value.clone_from(&entry.default_value);
            warnings.extend(regenerate_appearances(&mut self.inner, &refreshed, font)?);
        }
        self.touch();
        Ok(FormOperationSummary {
            fields_before: before,
            fields_after: before,
            widgets_flattened: 0,
            annotations_flattened: 0,
            warnings,
        })
    }
}
