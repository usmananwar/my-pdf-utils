//! `AcroForm` field utilities on [`Document`]: collision detection, unique
//! renaming, and dropping the interactive form.
//!
//! Field names are fully qualified dot-joined names assembled from the
//! `/T` entries along the field tree. Two fields can carry the same name
//! after documents are combined (merge or mix), which most viewers treat
//! as one field: values and appearances then overwrite each other. The
//! rename policy resolves that by giving every terminal field after the
//! first a unique name; the drop policy removes the interactive form
//! entirely (fields and page widget annotations).

use std::collections::{HashMap, HashSet};

use lopdf::{Object, ObjectId};
use mpdfu_runtime::Result;

use crate::Document;
use crate::document::{
    catalog_id, dict_name, page_ids, rebuild_acroform_fields, resolved_array_owned,
    resolved_dict_owned, text_value,
};
use crate::model::{
    FormFieldCollision, FormFieldCollisionPolicy, FormFieldCollisionReport, FormFieldRename,
    OperationSummary,
};

/// One field-tree node (a non-widget entry) with its resolved name.
#[derive(Debug, Clone)]
struct FieldNode {
    /// Fully qualified name.
    name: String,
    /// Object id when the entry is an indirect reference.
    id: Option<ObjectId>,
    /// Whether the node has no field children (a real fillable field).
    terminal: bool,
}

fn walk_nodes(
    doc: &lopdf::Document,
    entry: &Object,
    prefix: &str,
    out: &mut Vec<FieldNode>,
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
        (true, Some(name)) => name,
        (false, Some(name)) => format!("{prefix}.{name}"),
        (false, None) => prefix.to_owned(),
        (true, None) => String::new(),
    };
    let subtype = dict_name(doc, &dict, b"Subtype");
    let widget_only = subtype.as_deref() == Some("Widget") && !dict.has(b"T") && !dict.has(b"FT");
    let kids = dict
        .get(b"Kids")
        .ok()
        .and_then(|o| resolved_array_owned(doc, o))
        .unwrap_or_default();
    let mut field_kids: Vec<Object> = Vec::new();
    for kid in kids {
        let Some(kid_dict) = resolved_dict_owned(doc, &kid) else {
            continue;
        };
        let kid_widget_only = dict_name(doc, &kid_dict, b"Subtype").as_deref() == Some("Widget")
            && !kid_dict.has(b"T")
            && !kid_dict.has(b"FT");
        if !kid_widget_only {
            field_kids.push(kid);
        }
    }
    if !widget_only && (!full_name.is_empty() || dict.has(b"FT")) {
        out.push(FieldNode {
            name: full_name.clone(),
            id,
            terminal: field_kids.is_empty(),
        });
    }
    for kid in &field_kids {
        walk_nodes(doc, kid, &full_name, out, visited, depth + 1);
    }
}

/// Every field-tree node in document order.
fn collect_nodes(doc: &lopdf::Document) -> Vec<FieldNode> {
    let mut out = Vec::new();
    if let Ok(catalog) = doc.catalog() {
        if let Some(acroform_obj) = catalog.get(b"AcroForm").ok().cloned() {
            if let Some(acroform) = resolved_dict_owned(doc, &acroform_obj) {
                if let Some(fields_obj) = acroform.get(b"Fields").ok().cloned() {
                    if let Some(fields) = resolved_array_owned(doc, &fields_obj) {
                        let mut visited: HashSet<ObjectId> = HashSet::new();
                        for field in &fields {
                            walk_nodes(doc, field, "", &mut out, &mut visited, 0);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Duplicate terminal field names, in first-seen order.
fn collisions_of(nodes: &[FieldNode]) -> Vec<FormFieldCollision> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for node in nodes.iter().filter(|node| node.terminal) {
        if node.name.is_empty() {
            continue;
        }
        if let Some(position) = index.get(node.name.as_str()) {
            counts[*position].1 += 1;
        } else {
            index.insert(node.name.as_str(), counts.len());
            counts.push((node.name.clone(), 1));
        }
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(name, occurrences)| FormFieldCollision { name, occurrences })
        .collect()
}

/// Unique segment: `base_2`, `base_3`, … not already used as a full name.
fn unique_segment(base: &str, parent: &str, used: &HashSet<String>) -> Option<(String, String)> {
    for suffix in 2..=u32::MAX {
        let segment = format!("{base}_{suffix}");
        let full = if parent.is_empty() {
            segment.clone()
        } else {
            format!("{parent}.{segment}")
        };
        if !used.contains(&full) {
            return Some((segment, full));
        }
    }
    None
}

fn rename_duplicates(doc: &mut lopdf::Document, nodes: &[FieldNode]) -> Vec<FormFieldRename> {
    let mut used: HashSet<String> = nodes
        .iter()
        .filter(|node| !node.name.is_empty())
        .map(|node| node.name.clone())
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut renames: Vec<FormFieldRename> = Vec::new();
    for node in nodes.iter().filter(|node| node.terminal) {
        if node.name.is_empty() {
            continue;
        }
        if seen.insert(node.name.clone()) {
            continue;
        }
        let Some(id) = node.id else {
            continue;
        };
        let (parent, base) = match node.name.rsplit_once('.') {
            Some((parent, last)) => (parent.to_owned(), last.to_owned()),
            None => (String::new(), node.name.clone()),
        };
        let Some((segment, new_name)) = unique_segment(&base, &parent, &used) else {
            continue;
        };
        let Ok(dict) = doc.get_dictionary_mut(id) else {
            continue;
        };
        dict.set(b"T", Object::string_literal(segment.as_str()));
        used.insert(new_name.clone());
        renames.push(FormFieldRename {
            from: node.name.clone(),
            to: new_name,
        });
    }
    renames
}

/// Remove the `AcroForm` entry and every widget annotation from its pages.
fn drop_forms(doc: &mut lopdf::Document) -> usize {
    let dropped = collect_nodes(doc).len();
    for page_id in page_ids(doc) {
        let annots_obj = match doc.get_dictionary(page_id) {
            Ok(page) => page.get(b"Annots").ok().cloned(),
            Err(_) => None,
        };
        let Some(annots_obj) = annots_obj else {
            continue;
        };
        let mut remaining: Vec<Object> = Vec::new();
        if let Some(items) = resolved_array_owned(doc, &annots_obj) {
            for item in items {
                let is_widget = resolved_dict_owned(doc, &item).is_some_and(|dict| {
                    dict_name(doc, &dict, b"Subtype").as_deref() == Some("Widget")
                });
                if !is_widget {
                    remaining.push(item);
                }
            }
        }
        match annots_obj {
            Object::Reference(array_id) => {
                if let Ok(object) = doc.get_object_mut(array_id) {
                    if let Ok(array) = object.as_array_mut() {
                        *array = remaining;
                    }
                }
            }
            _ => {
                if let Ok(page) = doc.get_dictionary_mut(page_id) {
                    page.set(b"Annots", Object::Array(remaining));
                }
            }
        }
    }
    if let Some(catalog_id) = catalog_id(doc) {
        if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
            catalog.remove(b"AcroForm");
        }
    }
    doc.prune_objects();
    dropped
}

impl Document {
    /// Duplicate terminal form-field names in this document, in
    /// first-seen order. Empty when every name is unique.
    #[must_use]
    pub fn form_field_collisions(&self) -> Vec<FormFieldCollision> {
        collisions_of(&collect_nodes(&self.inner))
    }

    /// Apply a collision policy to the form fields.
    ///
    /// - [`FormFieldCollisionPolicy::Rename`] renames the second and later
    ///   occurrences of each duplicate name to unique `<name>_<n>` names
    ///   (the optional `AcroForm /Names` field tree is removed because it
    ///   would otherwise keep stale keys; the `/Fields` array is
    ///   authoritative and is rebuilt).
    /// - [`FormFieldCollisionPolicy::Drop`] removes the `AcroForm` entry
    ///   and every widget annotation from its pages.
    /// - [`FormFieldCollisionPolicy::Keep`] changes nothing.
    ///
    /// The returned report always lists the collisions found before any
    /// change, so a frontend can offer "fail on collision" without
    /// mutating the document.
    ///
    /// # Errors
    /// Unsupported-input category when a field dictionary cannot be
    /// updated.
    pub fn resolve_form_field_collisions(
        &mut self,
        policy: FormFieldCollisionPolicy,
    ) -> Result<FormFieldCollisionReport> {
        let nodes = collect_nodes(&self.inner);
        let collisions = collisions_of(&nodes);
        let mut report = FormFieldCollisionReport {
            collisions,
            renamed: Vec::new(),
            dropped_fields: 0,
        };
        match policy {
            FormFieldCollisionPolicy::Keep => {}
            FormFieldCollisionPolicy::Rename => {
                if report.collisions.is_empty() {
                    return Ok(report);
                }
                report.renamed = rename_duplicates(&mut self.inner, &nodes);
                remove_field_name_tree(&mut self.inner);
                rebuild_acroform_fields(&mut self.inner);
                self.touch();
            }
            FormFieldCollisionPolicy::Drop => {
                report.dropped_fields = drop_forms(&mut self.inner);
                self.touch();
            }
        }
        Ok(report)
    }

    /// Drop the interactive form (the `AcroForm` entry and page widget
    /// annotations) without touching other annotations.
    ///
    /// Returns how many field-tree entries were removed.
    ///
    /// # Errors
    /// Never fails today; the signature is fallible for API symmetry.
    pub fn drop_form_fields(&mut self) -> Result<OperationSummary> {
        let pages_before = self.page_count();
        let dropped = drop_forms(&mut self.inner);
        self.touch();
        Ok(OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings: if dropped == 0 {
                Vec::new()
            } else {
                vec![format!(
                    "{dropped} interactive form entry(ies) were dropped"
                )]
            },
        })
    }
}

/// Remove the optional `/AcroForm /Names /Fields` name tree.
fn remove_field_name_tree(doc: &mut lopdf::Document) {
    let Some(catalog_id) = catalog_id(doc) else {
        return;
    };
    let acroform_obj = match doc.get_dictionary(catalog_id) {
        Ok(catalog) => catalog.get(b"AcroForm").ok().cloned(),
        Err(_) => None,
    };
    let Some(acroform_obj) = acroform_obj else {
        return;
    };
    let Some(acroform_id) = acroform_obj.as_reference().ok() else {
        return;
    };
    let names_obj = match doc.get_dictionary(acroform_id) {
        Ok(acroform) => acroform.get(b"Names").ok().cloned(),
        Err(_) => None,
    };
    let Some(names_obj) = names_obj else {
        return;
    };
    if let Ok(names_id) = names_obj.as_reference() {
        if let Ok(names) = doc.get_dictionary_mut(names_id) {
            names.remove(b"Fields");
        }
    } else if let Ok(acroform) = doc.get_dictionary_mut(acroform_id) {
        if let Ok(entry) = acroform.get_mut(b"Names") {
            if let Ok(dict) = entry.as_dict_mut() {
                dict.remove(b"Fields");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::FormFieldCollisionPolicy;

    use super::{FieldNode, collisions_of};

    fn node(name: &str, terminal: bool) -> FieldNode {
        FieldNode {
            name: name.to_owned(),
            id: None,
            terminal,
        }
    }

    #[test]
    fn only_terminal_duplicates_are_collisions() {
        let nodes = vec![
            node("addr", false),
            node("addr", true),
            node("addr.city", true),
            node("addr.city", true),
            node("other", true),
        ];
        let collisions = collisions_of(&nodes);
        assert_eq!(collisions.len(), 1);
        assert_eq!(collisions[0].name, "addr.city");
        assert_eq!(collisions[0].occurrences, 2);
    }

    #[test]
    fn policies_are_stable_names() {
        assert_eq!(
            FormFieldCollisionPolicy::default(),
            FormFieldCollisionPolicy::Rename
        );
        assert_ne!(
            FormFieldCollisionPolicy::Keep,
            FormFieldCollisionPolicy::Drop
        );
    }
}
