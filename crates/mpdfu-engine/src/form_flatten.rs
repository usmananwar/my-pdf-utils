//! Tab-order management and form flattening on [`Document`].
//!
//! Tab order is written where conforming viewers read it: the field-tree
//! order for the document sequence, the page `/Annots` order for each
//! page, and `/Tabs /S` on pages carrying widgets so annotation order is
//! honoured. The GUI's logical Tab/Shift+Tab traversal uses the same
//! document sequence reported here.
//!
//! Flattening paints every widget appearance into the page content as a
//! `Form` `XObject` and then removes the field tree, the widget annotations,
//! and the `/AcroForm` entry, leaving zero interactive fields. Documents
//! carrying XFA are refused with a clear limitation instead of silently
//! dropping the XFA content.

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::Result;

use crate::Document;
use crate::document::{
    box_from_array, catalog_id, float_value, materialize_page, page_ids, resolve,
    resolved_array_owned, resolved_dict_owned,
};
use crate::form_appearance::{checked_rect, name};
use crate::form_field::{
    Container, FieldEntry, collect_fields, read_container, widget_pages, xfa_info,
};
use crate::model::{FlattenOptions, FormOperationSummary, PageBox, PageTabOrder};

fn usage(message: impl Into<String>) -> mpdfu_runtime::MpdfuError {
    mpdfu_runtime::MpdfuError::usage(message)
}

fn unsupported(message: impl Into<String>) -> mpdfu_runtime::MpdfuError {
    mpdfu_runtime::MpdfuError::unsupported(message)
}

/// Widget id to owning field name.
fn widget_names(entries: &[FieldEntry]) -> HashMap<ObjectId, String> {
    let mut map = HashMap::new();
    for entry in entries {
        for widget in &entry.widgets {
            if let Some(id) = widget.id {
                map.entry(id).or_insert_with(|| entry.name.clone());
            }
        }
    }
    map
}

/// Minimum tab rank of every field node and ancestor.
fn node_ranks(entries: &[FieldEntry], ranks: &HashMap<String, usize>) -> HashMap<ObjectId, usize> {
    let mut map: HashMap<ObjectId, usize> = HashMap::new();
    for entry in entries {
        let Some(rank) = ranks.get(&entry.name).copied() else {
            continue;
        };
        let ids = entry.ancestors.iter().copied().chain(entry.node_id);
        for id in ids {
            map.entry(id)
                .and_modify(|value| *value = (*value).min(rank))
                .or_insert(rank);
        }
    }
    map
}

/// Stable-sort one field-tree container by terminal rank.
fn sort_container(
    doc: &mut lopdf::Document,
    container: Container,
    node_ranks: &HashMap<ObjectId, usize>,
) -> Result<()> {
    let items = read_container(doc, container);
    let mut keyed: Vec<(usize, usize, Object)> = items
        .into_iter()
        .enumerate()
        .map(|(position, item)| {
            let rank = item
                .as_reference()
                .ok()
                .and_then(|id| node_ranks.get(&id).copied())
                .unwrap_or(usize::MAX);
            (rank, position, item)
        })
        .collect();
    keyed.sort_by_key(|(rank, position, _)| (*rank, *position));
    let children: Vec<ObjectId> = keyed
        .iter()
        .filter_map(|(_, _, item)| item.as_reference().ok())
        .collect();
    let sorted: Vec<Object> = keyed.into_iter().map(|(_, _, item)| item).collect();
    crate::form_field::write_container(doc, container, sorted)?;
    for child in children {
        if doc
            .get_dictionary(child)
            .is_ok_and(|dict| dict.has(b"Kids"))
        {
            sort_container(doc, Container::Kids(child), node_ranks)?;
        }
    }
    Ok(())
}

/// Reorder one page's annotations by field rank and mark `/Tabs /S`.
fn reorder_page(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    ranks: &HashMap<String, usize>,
    names: &HashMap<ObjectId, String>,
) -> Result<usize> {
    let existing = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Annots").ok().cloned());
    let Some(existing) = existing else {
        return Ok(0);
    };
    let items = resolved_array_owned(doc, &existing).unwrap_or_default();
    let count = items.len();
    let mut keyed: Vec<(usize, usize, Object)> = items
        .into_iter()
        .enumerate()
        .map(|(position, item)| {
            let rank = item
                .as_reference()
                .ok()
                .and_then(|id| names.get(&id))
                .and_then(|name| ranks.get(name))
                .copied()
                .unwrap_or(usize::MAX);
            (rank, position, item)
        })
        .collect();
    keyed.sort_by_key(|(rank, position, _)| (*rank, *position));
    let sorted: Vec<Object> = keyed.into_iter().map(|(_, _, item)| item).collect();
    match existing {
        Object::Reference(array_id) => {
            let object = doc
                .get_object_mut(array_id)
                .map_err(|_| unsupported("the page annotation array cannot be updated"))?;
            *object = Object::Array(sorted);
        }
        _ => {
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Annots", Object::Array(sorted));
            }
        }
    }
    if let Ok(page) = doc.get_dictionary_mut(page_id) {
        page.set(b"Tabs", name("S"));
    }
    Ok(count)
}

impl Document {
    /// Tab order as plain data: document sequence and per-page widget
    /// sequences (the same view [`Document::acroform_report`] returns).
    #[must_use]
    pub fn form_tab_order(&self) -> (Vec<String>, Vec<PageTabOrder>) {
        let report = self.acroform_report();
        (report.document_tab_order, report.page_tab_orders)
    }

    /// Rewrite the document tab order.
    ///
    /// `order` must list every field name exactly once. The field tree, each
    /// page's annotation order, and `/Tabs /S` are all updated so viewers
    /// and the GUI traversal agree.
    ///
    /// # Errors
    /// Usage errors when the list is not an exact permutation of the
    /// document's field names (duplicate field names in the document are
    /// refused as ambiguous).
    pub fn set_form_tab_order(&mut self, order: &[String]) -> Result<FormOperationSummary> {
        let entries = collect_fields(&self.inner);
        let before = entries.len();
        let mut unique: Vec<String> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for entry in &entries {
            if !seen.insert(entry.name.as_str()) {
                return Err(usage(format!(
                    "field name '{}' is duplicated; resolve the collision before editing tab order",
                    entry.name
                )));
            }
            unique.push(entry.name.clone());
        }
        let requested: HashSet<&str> = order.iter().map(String::as_str).collect();
        if order.len() != unique.len() || requested.len() != order.len() {
            return Err(usage(format!(
                "tab order must list each of the {} field(s) exactly once",
                unique.len()
            )));
        }
        for name in &unique {
            if !requested.contains(name.as_str()) {
                return Err(usage(format!("tab order is missing field '{name}'")));
            }
        }
        let ranks: HashMap<String, usize> = order
            .iter()
            .enumerate()
            .map(|(rank, name)| (name.clone(), rank))
            .collect();
        let acroform = crate::form_appearance::ensure_acroform(&mut self.inner)?;
        let nodes = node_ranks(&entries, &ranks);
        sort_container(&mut self.inner, Container::Root(acroform), &nodes)?;
        let names = widget_names(&entries);
        for page_id in page_ids(&self.inner) {
            reorder_page(&mut self.inner, page_id, &ranks, &names)?;
        }
        self.touch();
        Ok(FormOperationSummary {
            fields_before: before,
            fields_after: before,
            ..FormOperationSummary::default()
        })
    }

    /// Rewrite the widget order of one page (the per-page tab sequence).
    ///
    /// `order` must list every field with a widget on the page exactly
    /// once. Other pages are untouched.
    ///
    /// # Errors
    /// Usage errors for an out-of-range page or a list that is not an exact
    /// permutation of that page's field names.
    pub fn set_page_tab_order(
        &mut self,
        page_number: u32,
        order: &[String],
    ) -> Result<FormOperationSummary> {
        self.require_in_range(&[page_number], "form tab-order")?;
        let entries = collect_fields(&self.inner);
        let before = entries.len();
        let page_id = self
            .inner
            .get_pages()
            .get(&page_number)
            .copied()
            .ok_or_else(|| usage(format!("page {page_number} is out of range")))?;
        let names = widget_names(&entries);
        let mut page_names: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for widget in crate::document::annot_ref_ids(&self.inner, page_id) {
            if let Some(name) = names.get(&widget) {
                if seen.insert(name.clone()) {
                    page_names.push(name.clone());
                }
            }
        }
        let requested: HashSet<&str> = order.iter().map(String::as_str).collect();
        if order.len() != page_names.len() || requested.len() != order.len() {
            return Err(usage(format!(
                "page {page_number} tab order must list each of its {} field(s) exactly once",
                page_names.len()
            )));
        }
        for name in &page_names {
            if !requested.contains(name.as_str()) {
                return Err(usage(format!(
                    "page {page_number} tab order is missing field '{name}'"
                )));
            }
        }
        let ranks: HashMap<String, usize> = order
            .iter()
            .enumerate()
            .map(|(rank, name)| (name.clone(), rank))
            .collect();
        reorder_page(&mut self.inner, page_id, &ranks, &names)?;
        self.touch();
        Ok(FormOperationSummary {
            fields_before: before,
            fields_after: before,
            ..FormOperationSummary::default()
        })
    }

    /// Flatten the interactive form into static page content.
    ///
    /// Every widget appearance is painted into its page (as a `Form`
    /// `XObject`), then the field tree, widget annotations, and `/AcroForm`
    /// entry are removed. With [`FlattenOptions::flatten_annotations`]
    /// every other annotation that has an appearance is painted and
    /// removed too. Non-targeted page content is untouched.
    ///
    /// # Errors
    /// Unsupported-input category when the document carries XFA form data
    /// (it would be dropped silently) or when the page content cannot be
    /// extended.
    #[allow(
        clippy::too_many_lines,
        reason = "appearance preparation, painting, and field-tree removal in one pass"
    )]
    pub fn flatten_form_fields(
        &mut self,
        options: &FlattenOptions,
    ) -> Result<FormOperationSummary> {
        let xfa = xfa_info(&self.inner);
        if xfa.present {
            return Err(unsupported(
                "this document carries XFA form data; flattening the interactive form would drop the XFA content, which is not supported - remove or convert the XFA form first",
            ));
        }
        let entries = collect_fields(&self.inner);
        let fields_before = entries.len();
        let mut warnings: Vec<String> = Vec::new();
        let signed = entries.iter().any(|entry| {
            entry.kind == crate::model::AcroFieldKind::Signature && entry.value.is_some()
        });
        if signed {
            warnings.push(
                "a signed signature field was flattened; the visible appearance is kept but the signature is no longer interactive and its validity cannot be checked"
                    .to_owned(),
            );
        }
        let names = widget_names(&entries);
        let widget_ids: HashSet<ObjectId> = names.keys().copied().collect();
        // Make sure every widget has a visible appearance before painting
        // it; otherwise it would have to stay interactive.
        if !entries.is_empty() {
            let acroform = crate::form_appearance::ensure_acroform(&mut self.inner)?;
            let font = crate::form_appearance::ensure_form_font(&mut self.inner, acroform)?;
            for entry in &entries {
                let missing = entry.widgets.iter().any(|widget| {
                    let Some(id) = widget.id else {
                        return true;
                    };
                    self.inner
                        .get_dictionary(id)
                        .ok()
                        .is_none_or(|dict| normal_appearance(&self.inner, dict).is_none())
                });
                if missing {
                    if let Err(err) =
                        crate::form_field::regenerate_appearances(&mut self.inner, entry, font)
                    {
                        warnings.push(format!(
                            "appearances for field '{}' could not be regenerated: {err}",
                            entry.name
                        ));
                    }
                }
            }
        }
        let mut widgets_flattened = 0_usize;
        let mut annotations_flattened = 0_usize;
        for page_id in page_ids(&self.inner) {
            let existing = self
                .inner
                .get_dictionary(page_id)
                .ok()
                .and_then(|page| page.get(b"Annots").ok().cloned());
            let Some(existing) = existing else {
                continue;
            };
            let items = resolved_array_owned(&self.inner, &existing).unwrap_or_default();
            let mut kept: Vec<Object> = Vec::new();
            for item in items {
                let annot_id = item.as_reference().ok();
                let is_widget = annot_id.is_some_and(|id| widget_ids.contains(&id));
                let flatten = is_widget || options.flatten_annotations;
                if !flatten {
                    kept.push(item);
                    continue;
                }
                match paint_annotation(&mut self.inner, page_id, &item) {
                    Ok(true) => {
                        if is_widget {
                            widgets_flattened += 1;
                        } else {
                            annotations_flattened += 1;
                        }
                    }
                    Ok(false) => {
                        if is_widget {
                            // The interactive form is removed entirely: a
                            // widget that cannot be painted is dropped and
                            // reported instead of staying interactive.
                            warnings.push(
                                "a widget without a usable appearance was removed without painting"
                                    .to_owned(),
                            );
                        } else {
                            kept.push(item);
                        }
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "an annotation could not be painted and was kept: {err}"
                        ));
                        kept.push(item);
                    }
                }
            }
            match existing {
                Object::Reference(array_id) => {
                    if let Ok(object) = self.inner.get_object_mut(array_id) {
                        *object = Object::Array(kept);
                    }
                }
                _ => {
                    if let Ok(page) = self.inner.get_dictionary_mut(page_id) {
                        page.set(b"Annots", Object::Array(kept));
                    }
                }
            }
        }

        // Drop the field tree and the interactive form entry.
        for entry in &entries {
            if let Some(id) = entry.node_id {
                for descendant in descendants(&self.inner, id) {
                    self.inner.objects.remove(&descendant);
                }
            }
        }
        if let Some(catalog_id) = catalog_id(&self.inner) {
            if let Ok(catalog) = self.inner.get_dictionary_mut(catalog_id) {
                catalog.remove(b"AcroForm");
            }
        }
        self.inner.prune_objects();
        let remaining_fields = collect_fields(&self.inner).len();
        if remaining_fields > 0 {
            warnings.push(format!(
                "{remaining_fields} field(s) were still reachable after flattening"
            ));
        }
        self.touch();
        Ok(FormOperationSummary {
            fields_before,
            fields_after: remaining_fields,
            widgets_flattened,
            annotations_flattened,
            warnings,
        })
    }
}

/// Object ids reachable through a node's `/Kids` tree (including the node).
fn descendants(doc: &lopdf::Document, root: ObjectId) -> Vec<ObjectId> {
    let mut out = Vec::new();
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        out.push(id);
        if let Ok(dict) = doc.get_dictionary(id) {
            if let Ok(kids) = dict.get(b"Kids").and_then(|object| object.as_array()) {
                for kid in kids {
                    if let Ok(kid_id) = kid.as_reference() {
                        stack.push(kid_id);
                    }
                }
            }
        }
    }
    out
}

/// Normal appearance object of an annotation (state-aware for buttons).
fn normal_appearance(doc: &lopdf::Document, annot: &Dictionary) -> Option<Object> {
    let ap = annot.get(b"AP").ok()?;
    let ap = resolved_dict_owned(doc, ap)?;
    let normal = ap.get(b"N").ok()?;
    let resolved = resolve(doc, normal)?;
    match resolved {
        Object::Stream(_) => Some(normal.clone()),
        Object::Dictionary(states) => {
            let state = annot
                .get(b"AS")
                .ok()
                .and_then(|object| object.as_name().ok());
            if let Some(state) = state {
                if let Ok(appearance) = states.get(state) {
                    return Some(appearance.clone());
                }
            }
            for (key, appearance) in states {
                if key.as_slice() != b"Off" {
                    return Some(appearance.clone());
                }
            }
            None
        }
        _ => None,
    }
}

/// Matrix placing the appearance's transformed bounding box in `rect`.
fn placement_matrix(rect: PageBox, bbox: PageBox, matrix: [f64; 6]) -> [f64; 6] {
    let points = [
        (bbox.x1, bbox.y1),
        (bbox.x1, bbox.y2),
        (bbox.x2, bbox.y1),
        (bbox.x2, bbox.y2),
    ];
    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut max_x = f64::MIN;
    let mut max_y = f64::MIN;
    for (x, y) in points {
        let tx = matrix[0] * x + matrix[2] * y + matrix[4];
        let ty = matrix[1] * x + matrix[3] * y + matrix[5];
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    let width = (max_x - min_x).max(f64::EPSILON);
    let height = (max_y - min_y).max(f64::EPSILON);
    let sx = rect.width() / width;
    let sy = rect.height() / height;
    [sx, 0.0, 0.0, sy, rect.x1 - min_x * sx, rect.y1 - min_y * sy]
}

/// Paint one annotation's appearance into its page; `false` when there is
/// no usable appearance.
///
/// Shared with the content-insertion module, which flattens links and other
/// annotations independently of the interactive form.
pub(crate) fn paint_annotation(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    item: &Object,
) -> Result<bool> {
    let Some(annot) = resolved_dict_owned(doc, item) else {
        return Ok(false);
    };
    let Some(appearance) = normal_appearance(doc, &annot) else {
        return Ok(false);
    };
    let Some(stream) = resolve(doc, &appearance)
        .and_then(|object| object.as_stream().ok())
        .cloned()
    else {
        return Ok(false);
    };
    let bbox = stream
        .dict
        .get(b"BBox")
        .ok()
        .and_then(|object| box_from_array(doc, object));
    let rect = annot
        .get(b"Rect")
        .ok()
        .and_then(|object| box_from_array(doc, object))
        .or(bbox);
    let (Some(bbox), Some(rect)) = (bbox, rect) else {
        return Ok(false);
    };
    let Some(rect) = checked_rect(rect.x1, rect.y1, rect.x2, rect.y2) else {
        return Ok(false);
    };
    let matrix = appearance_matrix(doc, &stream);
    let appearance_id = match appearance {
        Object::Reference(id) => id,
        other => crate::document::add_object_checked(doc, other)?,
    };
    let resource = add_xobject_resource(doc, page_id, appearance_id)?;
    let cm = placement_matrix(rect, bbox, matrix);
    let snippet = format!(
        "q {} {} {} {} {} {} cm /{} Do Q\n",
        crate::form_appearance::number_text(cm[0]),
        crate::form_appearance::number_text(cm[1]),
        crate::form_appearance::number_text(cm[2]),
        crate::form_appearance::number_text(cm[3]),
        crate::form_appearance::number_text(cm[4]),
        crate::form_appearance::number_text(cm[5]),
        resource,
    );
    append_page_content(doc, page_id, snippet.as_bytes())?;
    Ok(true)
}

/// `/Matrix` of an appearance stream (identity when absent or malformed).
fn appearance_matrix(doc: &lopdf::Document, stream: &Stream) -> [f64; 6] {
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let Some(items) = stream
        .dict
        .get(b"Matrix")
        .ok()
        .and_then(|object| resolved_array_owned(doc, object))
    else {
        return identity;
    };
    if items.len() != 6 {
        return identity;
    }
    let mut matrix = identity;
    for (slot, item) in matrix.iter_mut().zip(items.iter()) {
        match float_value(doc, item) {
            Some(value) => *slot = value,
            None => return identity,
        }
    }
    matrix
}

/// Add `xobject` to the page resources under a fresh `/Fm<n>` name.
fn add_xobject_resource(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    xobject: ObjectId,
) -> Result<String> {
    materialize_page(doc, page_id)?;
    let resources = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Resources").ok().cloned())
        .ok_or_else(|| unsupported("the page has no resources dictionary"))?;
    let resources_id = match resources {
        Object::Reference(id) => id,
        Object::Dictionary(dict) => {
            let id = crate::document::add_object_checked(doc, Object::Dictionary(dict))?;
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            id
        }
        _ => return Err(unsupported("the page resources entry is not a dictionary")),
    };
    let mut xobjects = doc
        .get_dictionary(resources_id)
        .ok()
        .and_then(|dict| dict.get(b"XObject").ok().cloned())
        .and_then(|object| resolved_dict_owned(doc, &object))
        .unwrap_or_default();
    let mut chosen = None;
    for index in 0..10_000_u32 {
        let candidate = format!("Fm{index}");
        if !xobjects.has(candidate.as_bytes()) {
            chosen = Some(candidate);
            break;
        }
    }
    let chosen = chosen.ok_or_else(|| unsupported("the page has no free XObject resource name"))?;
    xobjects.set(chosen.as_bytes(), Object::Reference(xobject));
    if let Ok(resources) = doc.get_dictionary_mut(resources_id) {
        resources.set(b"XObject", Object::Dictionary(xobjects));
    }
    Ok(chosen)
}

/// Append a content snippet to a page, creating or extending its content.
///
/// Shared with the content-insertion module so overlays and flattened
/// annotations extend page content exactly like form appearances do.
pub(crate) fn append_page_content(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    snippet: &[u8],
) -> Result<()> {
    let existing = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Contents").ok().cloned());
    match existing {
        Some(Object::Reference(id)) => {
            let resolved = doc.get_object(id).ok().cloned();
            match resolved {
                Some(Object::Array(mut items)) => {
                    let new_id = crate::document::add_object_checked(
                        doc,
                        Object::Stream(Stream::new(Dictionary::new(), snippet.to_vec())),
                    )?;
                    items.push(Object::Reference(new_id));
                    if let Ok(object) = doc.get_object_mut(id) {
                        *object = Object::Array(items);
                    }
                }
                Some(Object::Stream(mut stream)) => {
                    let new_id = crate::document::add_object_checked(
                        doc,
                        Object::Stream(Stream::new(Dictionary::new(), snippet.to_vec())),
                    )?;
                    stream.dict.set(
                        b"Length",
                        Object::Integer(i64::try_from(stream.content.len()).unwrap_or(i64::MAX)),
                    );
                    if let Ok(object) = doc.get_object_mut(id) {
                        *object = Object::Stream(stream);
                    }
                    if let Ok(page) = doc.get_dictionary_mut(page_id) {
                        page.set(
                            b"Contents",
                            Object::Array(vec![Object::Reference(id), Object::Reference(new_id)]),
                        );
                    }
                }
                _ => {
                    let new_id = crate::document::add_object_checked(
                        doc,
                        Object::Stream(Stream::new(Dictionary::new(), snippet.to_vec())),
                    )?;
                    if let Ok(page) = doc.get_dictionary_mut(page_id) {
                        page.set(b"Contents", Object::Reference(new_id));
                    }
                }
            }
        }
        Some(Object::Array(mut items)) => {
            let new_id = crate::document::add_object_checked(
                doc,
                Object::Stream(Stream::new(Dictionary::new(), snippet.to_vec())),
            )?;
            items.push(Object::Reference(new_id));
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Contents", Object::Array(items));
            }
        }
        Some(Object::Stream(mut stream)) => {
            stream.content.extend_from_slice(snippet);
            stream.dict.set(
                b"Length",
                Object::Integer(i64::try_from(stream.content.len()).unwrap_or(i64::MAX)),
            );
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Contents", Object::Stream(stream));
            }
        }
        _ => {
            let stream = Stream::new(Dictionary::new(), snippet.to_vec());
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Contents", Object::Stream(stream));
            }
        }
    }
    Ok(())
}

/// Widget pages helper re-exported for tests of this module.
#[allow(dead_code, reason = "used by the unit tests and kept for symmetry")]
fn widget_page_map(doc: &lopdf::Document) -> HashMap<ObjectId, u32> {
    widget_pages(doc)
}
