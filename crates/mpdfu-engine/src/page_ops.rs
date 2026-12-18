//! Page-tree primitives on [`Document`]: remove, reorder, blank pages,
//! rotation, extract, and cross-document import.
//!
//! Page numbers are always 1-based and refer to current document order.
//! Every operation validates its selection before mutating anything, so
//! a rejected call leaves the document untouched. Operations return an
//! [`OperationSummary`] listing any loss they could not avoid.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use lopdf::{Dictionary, Object, Stream};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::{MpdfuError, Result};

use crate::document::{
    CopyState, Document, add_object_checked, append_to_root, capture_outlines_by_id, copy_page,
    dedup_numbers, delete_outlines, normalize_degrees, page_rotation, rebuild_acroform_fields,
    rebuild_outlines, root_pages_id, structural_ids,
};
use crate::model::{OperationSummary, OutlineEntry, PageSize};

fn usage(message: String) -> MpdfuError {
    MpdfuError::usage(message)
}

impl Document {
    /// Remove pages by 1-based number.
    ///
    /// Removing every page is rejected: a document with no pages is not
    /// a valid PDF for our readers to reopen. Outline entries and form
    /// fields that only existed on removed pages are dropped and listed
    /// in the summary warnings.
    ///
    /// # Errors
    /// Usage error for an empty selection, an out-of-range page, or a
    /// selection covering every page.
    pub fn remove_pages(&mut self, page_numbers: &[u32]) -> Result<OperationSummary> {
        let selection = dedup_numbers(page_numbers);
        if selection.is_empty() {
            return Err(usage("remove_pages: no pages were selected".to_owned()));
        }
        self.require_in_range(&selection, "remove_pages")?;
        let removed: HashSet<u32> = selection.iter().copied().collect();
        let pages = self.inner.get_pages();
        let retained: Vec<lopdf::ObjectId> = pages
            .iter()
            .filter(|(number, _)| !removed.contains(number))
            .map(|(_, id)| *id)
            .collect();
        if retained.is_empty() {
            return Err(usage(
                "remove_pages: removing every page would leave an empty document".to_owned(),
            ));
        }
        self.retain_pages(&retained)
    }

    /// Reorder pages to the given 1-based permutation of `1..=page_count`.
    ///
    /// Page objects keep their identities, so outlines keep pointing at
    /// the same pages (their displayed page numbers change accordingly).
    ///
    /// # Errors
    /// Usage error when the list is not an exact permutation.
    pub fn reorder_pages(&mut self, new_order: &[u32]) -> Result<OperationSummary> {
        let count = self.page_count();
        if new_order.len() != count as usize {
            return Err(usage(format!(
                "reorder_pages: got {} page number(s) for a {count}-page document",
                new_order.len()
            )));
        }
        self.require_in_range(new_order, "reorder_pages")?;
        let unique: HashSet<u32> = new_order.iter().copied().collect();
        if unique.len() != new_order.len() {
            return Err(usage(
                "reorder_pages: page numbers must not repeat".to_owned(),
            ));
        }
        let pages = self.inner.get_pages();
        let mut retained = Vec::with_capacity(new_order.len());
        for number in new_order {
            // Range was just validated against the same page map.
            if let Some(id) = pages.get(number) {
                retained.push(*id);
            }
        }
        self.retain_pages(&retained)
    }

    /// Append blank pages of the given size at the end of the document.
    ///
    /// New pages are empty (white when rendered) and carry the size as
    /// their media box.
    ///
    /// # Errors
    /// Usage error for a zero count, a count over 10,000, or a
    /// non-finite / non-positive / oversized page size.
    pub fn append_blank_pages(
        &mut self,
        count: usize,
        size: &PageSize,
    ) -> Result<OperationSummary> {
        if count == 0 {
            return Err(usage(
                "append_blank_pages: count must be at least 1".to_owned(),
            ));
        }
        if count > 10_000 {
            return Err(usage(
                "append_blank_pages: count must not exceed 10000".to_owned(),
            ));
        }
        for value in [size.width_points, size.height_points] {
            if !value.is_finite() || value <= 0.0 || value > 14_400.0 {
                return Err(usage(format!(
                    "append_blank_pages: page dimensions must be finite, positive, and at most 14400 points (got {value})"
                )));
            }
        }
        let pages_before = self.page_count();
        let root_id = root_pages_id(&self.inner)?;
        let mut new_ids = Vec::with_capacity(count);
        for _ in 0..count {
            let content_id = add_object_checked(
                &mut self.inner,
                Object::Stream(Stream::new(Dictionary::new(), Vec::new())),
            )?;
            let mut page = Dictionary::new();
            page.set(b"Type", Object::Name(b"Page".to_vec()));
            page.set(b"Parent", Object::Reference(root_id));
            page.set(
                b"MediaBox",
                Object::Array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    crate::document::number_object(size.width_points),
                    crate::document::number_object(size.height_points),
                ]),
            );
            page.set(b"Resources", Object::Dictionary(Dictionary::new()));
            page.set(b"Contents", Object::Reference(content_id));
            new_ids.push(add_object_checked(
                &mut self.inner,
                Object::Dictionary(page),
            )?);
        }
        append_to_root(&mut self.inner, root_id, &new_ids)?;
        self.touch();
        Ok(OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings: Vec::new(),
        })
    }

    /// Rotate a page by `delta_degrees` relative to its current rotation.
    ///
    /// # Errors
    /// Usage error when the page number is out of range.
    pub fn rotate_page(
        &mut self,
        page_number: u32,
        delta_degrees: i32,
    ) -> Result<OperationSummary> {
        self.require_in_range(&[page_number], "rotate_page")?;
        let page_id = self.page_id_for(page_number)?;
        let current = i64::from(page_rotation(&self.inner, page_id));
        let target = normalize_degrees(current + i64::from(delta_degrees));
        self.set_rotation_value(page_id, target)
    }

    /// Set a page's rotation to an absolute value (normalised to
    /// `0..360`).
    ///
    /// # Errors
    /// Usage error when the page number is out of range.
    pub fn set_page_rotation(
        &mut self,
        page_number: u32,
        degrees: i32,
    ) -> Result<OperationSummary> {
        self.require_in_range(&[page_number], "set_page_rotation")?;
        let page_id = self.page_id_for(page_number)?;
        let target = normalize_degrees(i64::from(degrees));
        self.set_rotation_value(page_id, target)
    }

    fn page_id_for(&self, page_number: u32) -> Result<lopdf::ObjectId> {
        self.inner
            .get_pages()
            .get(&page_number)
            .copied()
            .ok_or_else(|| usage(format!("page {page_number} is out of range")))
    }

    fn set_rotation_value(
        &mut self,
        page_id: lopdf::ObjectId,
        target: i32,
    ) -> Result<OperationSummary> {
        let pages_before = self.page_count();
        let dict = self
            .inner
            .get_dictionary_mut(page_id)
            .map_err(|_| MpdfuError::unsupported("a page dictionary cannot be updated"))?;
        dict.set(b"Rotate", Object::Integer(i64::from(target)));
        self.touch();
        Ok(OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings: Vec::new(),
        })
    }

    /// Build a new in-memory document containing exactly the selected
    /// pages, in the given order, with outlines and the form field list
    /// rebuilt for the survivors.
    ///
    /// The source document is untouched. This is the in-memory core of
    /// [`Document::extract_pages`] and the building block for merge,
    /// split, and mix frontends.
    ///
    /// # Errors
    /// Usage error for an empty, duplicate, or out-of-range selection.
    pub fn extract_to_document(
        &self,
        page_numbers: &[u32],
    ) -> Result<(Document, OperationSummary)> {
        self.extract_to_document_with_check(page_numbers, || Ok(()))
    }

    /// Build a selected-page document, invoking `check` before materializing
    /// each retained page.
    ///
    /// The source document is untouched if validation or the callback fails.
    ///
    /// # Errors
    /// Usage error for an empty, duplicate, or out-of-range selection, or any
    /// error returned by `check`.
    pub fn extract_to_document_with_check<F>(
        &self,
        page_numbers: &[u32],
        check: F,
    ) -> Result<(Document, OperationSummary)>
    where
        F: FnMut() -> Result<()>,
    {
        if page_numbers.is_empty() {
            return Err(usage("extract_pages: no pages were selected".to_owned()));
        }
        self.require_in_range(page_numbers, "extract_pages")?;
        let unique: HashSet<u32> = page_numbers.iter().copied().collect();
        if unique.len() != page_numbers.len() {
            return Err(usage(
                "extract_pages: page numbers must not repeat".to_owned(),
            ));
        }
        let pages = self.inner.get_pages();
        let retained: Vec<lopdf::ObjectId> = page_numbers
            .iter()
            .filter_map(|number| pages.get(number).copied())
            .collect();
        let mut extracted = Document {
            inner: self.inner.clone(),
            source_path: None,
            source_bytes: None,
            generation: 0,
            serialized: std::sync::Mutex::new(None),
            render_cache: std::sync::Mutex::new(None),
            linearized_hint: self.linearized_hint,
        };
        let summary = extracted.retain_pages_with_check(&retained, check)?;
        Ok((extracted, summary))
    }

    /// Extract a subset of pages, in the given order, to a new file.
    ///
    /// The extracted file is built from the selected pages and
    /// everything they reference, with outlines and the form field list
    /// rebuilt for the survivors. The destination is written atomically
    /// (see [`Document::save_as`] for collision semantics); the source
    /// document and file are never modified.
    ///
    /// # Errors
    ///
    /// - Usage error for an empty, duplicate, or out-of-range selection.
    /// - Output-collision category when `dest` exists without overwrite.
    pub fn extract_pages(
        &self,
        page_numbers: &[u32],
        dest: &Path,
        options: &WriteOptions,
    ) -> Result<OperationSummary> {
        let (mut extracted, retain_summary) = self.extract_to_document(page_numbers)?;
        let save_summary = extracted.save_as(dest, options)?;
        let mut warnings = retain_summary.warnings;
        warnings.extend(save_summary.warnings);
        Ok(OperationSummary {
            pages_before: retain_summary.pages_before,
            pages_after: extracted.page_count(),
            warnings,
        })
    }

    /// Replace the document outline with plain flattened entries.
    ///
    /// Each [`OutlineEntry`] carries a title, a nesting level, and an
    /// optional 1-based target page. Entries without a target, or whose
    /// target page does not exist, are skipped and counted in the
    /// summary warnings. An empty list removes the outline entirely.
    /// Per-entry styling attributes are not preserved (the outline is
    /// rebuilt from the entries).
    ///
    /// # Errors
    /// Unsupported-input category when the outline structure cannot be
    /// rewritten.
    pub fn replace_outlines(&mut self, entries: &[OutlineEntry]) -> Result<OperationSummary> {
        let pages_before = self.page_count();
        let mut mapped: Vec<(String, u32, lopdf::ObjectId)> = Vec::new();
        let mut skipped = 0usize;
        {
            let pages = self.inner.get_pages();
            for entry in entries {
                match entry
                    .page_number
                    .and_then(|number| pages.get(&number).copied())
                {
                    Some(page_id) => {
                        mapped.push((entry.title.clone(), entry.level.max(1), page_id));
                    }
                    None => skipped += 1,
                }
            }
        }
        let had_outline = !capture_outlines_by_id(&self.inner).is_empty();
        let mut warnings = Vec::new();
        if skipped > 0 {
            warnings.push(format!(
                "{skipped} outline entry(ies) had no page target in this document and were skipped"
            ));
        }
        if mapped.is_empty() {
            if had_outline {
                delete_outlines(&mut self.inner);
            }
        } else {
            rebuild_outlines(&mut self.inner, &mapped)?;
            warnings.push(
                "outline entries were rebuilt; per-entry styling attributes are not preserved"
                    .to_owned(),
            );
        }
        self.touch();
        Ok(OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings,
        })
    }

    /// Overwrite the document information dates with a fixed timestamp.
    ///
    /// Used by deterministic runs: `/CreationDate` and `/ModDate` in the
    /// information dictionary are set to `timestamp` (a PDF date string
    /// such as `D:20000101000000Z`). The information dictionary is created
    /// when the document has none.
    ///
    /// # Errors
    /// Unsupported-input category when the information dictionary cannot
    /// be updated.
    pub fn normalize_timestamps(&mut self, timestamp: &str) -> Result<OperationSummary> {
        let pages_before = self.page_count();
        let value = Object::string_literal(timestamp);
        let info_id = match self.inner.trailer.get(b"Info") {
            Ok(Object::Reference(id)) => Some(*id),
            _ => None,
        };
        if let Some(id) = info_id {
            let dict = self.inner.get_dictionary_mut(id).map_err(|_| {
                MpdfuError::unsupported("the document information dictionary cannot be updated")
            })?;
            dict.set(b"CreationDate", value.clone());
            dict.set(b"ModDate", value);
        } else {
            let mut dict = Dictionary::new();
            dict.set(b"CreationDate", value.clone());
            dict.set(b"ModDate", value);
            let id = add_object_checked(&mut self.inner, Object::Dictionary(dict))?;
            self.inner.trailer.set(b"Info", Object::Reference(id));
        }
        self.touch();
        Ok(OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings: Vec::new(),
        })
    }

    /// Import pages from another document, appended in the given order.
    ///
    /// Each imported page brings along the objects it references
    /// (contents, resources, fonts, images, annotations, and form-field
    /// ancestors of its widgets). References that point at pages of the
    /// source that were not imported (for example a link destination on
    /// another page) are dropped and counted in the summary warnings.
    /// Source outline entries targeting imported pages are appended to
    /// this document's outline; entries targeting other source pages are
    /// dropped and reported.
    ///
    /// # Errors
    /// Usage error for an empty or out-of-range selection in `source`.
    pub fn import_pages(
        &mut self,
        source: &Document,
        page_numbers: &[u32],
    ) -> Result<OperationSummary> {
        let selection = dedup_numbers(page_numbers);
        if selection.is_empty() {
            return Err(usage("import_pages: no pages were selected".to_owned()));
        }
        source.require_in_range(&selection, "import_pages")?;
        let pages_before = self.page_count();

        let src_pages_map = source.inner.get_pages();
        let selected_ids: Vec<lopdf::ObjectId> = selection
            .iter()
            .filter_map(|number| src_pages_map.get(number).copied())
            .collect();
        let source_page_set: HashSet<lopdf::ObjectId> = selected_ids.iter().copied().collect();
        let structural = structural_ids(&source.inner, &selected_ids);
        let dest_root = root_pages_id(&self.inner)?;
        let dest_outlines = capture_outlines_by_id(&self.inner);
        let src_outlines = capture_outlines_by_id(&source.inner);
        let fields_before =
            crate::document::collect_form_fields(&self.inner, &self.inner.get_pages()).len();

        let mut mapping: HashMap<lopdf::ObjectId, lopdf::ObjectId> = HashMap::new();
        let mut state = CopyState {
            source_pages: &source_page_set,
            structural: &structural,
            dropped: 0,
        };
        let mut new_page_ids = Vec::with_capacity(selected_ids.len());
        for src_page_id in &selected_ids {
            let new_id = copy_page(
                &source.inner,
                &mut self.inner,
                *src_page_id,
                dest_root,
                &mut mapping,
                &mut state,
            )?;
            new_page_ids.push(new_id);
        }
        append_to_root(&mut self.inner, dest_root, &new_page_ids)?;

        let mut warnings = Vec::new();
        if state.dropped > 0 {
            warnings.push(format!(
                "{} reference(s) inside imported pages pointed at source pages or structures that were not imported and were dropped",
                state.dropped
            ));
        }

        let fields_after = rebuild_acroform_fields(&mut self.inner);
        if fields_after < fields_before {
            warnings.push(format!(
                "{} pre-existing form field(s) are no longer listed in the form dictionary",
                fields_before - fields_after
            ));
        }

        // Combine outlines: existing entries keep their page objects;
        // imported entries are retargeted at the new page objects.
        let mut combined: Vec<(String, u32, lopdf::ObjectId)> = dest_outlines.clone();
        let mut dropped_outlines = 0usize;
        for (title, level, src_page_id) in &src_outlines {
            match mapping.get(src_page_id) {
                Some(new_id) => combined.push((title.clone(), *level, *new_id)),
                None => dropped_outlines += 1,
            }
        }
        if dropped_outlines > 0 {
            warnings.push(format!(
                "{dropped_outlines} source outline entry(ies) pointed to pages that were not imported and were dropped"
            ));
        }
        if !combined.is_empty() && (!dest_outlines.is_empty() || !src_outlines.is_empty()) {
            rebuild_outlines(&mut self.inner, &combined)?;
            warnings.push(
                "outline entries were rebuilt; per-entry styling attributes are not preserved"
                    .to_owned(),
            );
        }

        self.touch();
        Ok(OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings,
        })
    }
}
