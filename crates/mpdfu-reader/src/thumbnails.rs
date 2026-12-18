//! Progressive thumbnail bookkeeping for the reader side panel.
//!
//! The model never renders anything itself and never allocates one entry
//! per page up front: it tracks which 1-based page indices are ready or
//! failed, and hands out small bounded batches on request. A GUI renders at
//! most a couple of those per frame and keeps its own bounded texture
//! cache, so a 2,000-page document stays usable and memory stays flat.
//!
//! Visible-range requests come first (the pages the panel is actually
//! showing); when the visible pages are done, the scan cursor walks the rest
//! of the document in order.

use std::collections::BTreeSet;

/// Default cap on thumbnails rendered per request.
pub const DEFAULT_THUMBNAIL_BATCH: usize = 2;

/// Bookkeeping for lazy thumbnail generation.
#[derive(Debug, Clone)]
pub struct ThumbnailModel {
    page_count: usize,
    ready: BTreeSet<usize>,
    failed: BTreeSet<usize>,
    in_flight: BTreeSet<usize>,
    scan_cursor: usize,
    visible: Option<(usize, usize)>,
}

impl ThumbnailModel {
    /// A model for a `page_count`-page document.
    #[must_use]
    pub fn new(page_count: usize) -> Self {
        Self {
            page_count,
            ready: BTreeSet::new(),
            failed: BTreeSet::new(),
            in_flight: BTreeSet::new(),
            scan_cursor: 1,
            visible: None,
        }
    }

    /// Number of pages.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// Mark the pages currently on screen (1-based, inclusive).
    pub fn set_visible(&mut self, first: usize, last: usize) {
        let first = first.clamp(1, self.page_count.max(1));
        let last = last.clamp(first, self.page_count.max(1));
        self.visible = Some((first, last));
    }

    /// Clear the visible range (panel closed).
    pub fn clear_visible(&mut self) {
        self.visible = None;
    }

    /// Whether a thumbnail is ready.
    #[must_use]
    pub fn is_ready(&self, page: usize) -> bool {
        self.ready.contains(&page)
    }

    /// Whether generation failed for a page.
    #[must_use]
    pub fn is_failed(&self, page: usize) -> bool {
        self.failed.contains(&page)
    }

    /// Ready thumbnails.
    #[must_use]
    pub fn ready_count(&self) -> usize {
        self.ready.len()
    }

    /// Completion fraction in `0.0..=1.0` (failed pages count as done).
    #[must_use]
    pub fn progress(&self) -> f32 {
        if self.page_count == 0 {
            return 1.0;
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "page counts are far below the exactly representable integer range"
        )]
        let fraction = (self.ready.len() + self.failed.len()) as f32 / self.page_count as f32;
        fraction.clamp(0.0, 1.0)
    }

    /// Whether every page is ready or failed.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.ready.len() + self.failed.len() >= self.page_count
    }

    /// Request up to `limit` pages to render, marking them in flight.
    ///
    /// Visible pages are handed out first, then the scan cursor continues
    /// through the document. Returns 1-based page numbers.
    pub fn request(&mut self, limit: usize) -> Vec<u32> {
        let limit = limit.min(64);
        let mut out = Vec::with_capacity(limit);
        if let Some((first, last)) = self.visible {
            for page in first..=last {
                if out.len() >= limit {
                    return out;
                }
                if self.is_pending(page) {
                    self.in_flight.insert(page);
                    out.push(as_page_number(page));
                }
            }
        }
        while out.len() < limit && self.scan_cursor <= self.page_count {
            let page = self.scan_cursor;
            self.scan_cursor = self.scan_cursor.saturating_add(1);
            if self.is_pending(page) {
                self.in_flight.insert(page);
                out.push(as_page_number(page));
            }
        }
        out
    }

    fn is_pending(&self, page: usize) -> bool {
        page >= 1
            && page <= self.page_count
            && !self.ready.contains(&page)
            && !self.failed.contains(&page)
            && !self.in_flight.contains(&page)
    }

    /// Record a rendered thumbnail.
    pub fn mark_ready(&mut self, page: u32) {
        let page = usize::try_from(page).unwrap_or(usize::MAX);
        self.in_flight.remove(&page);
        self.failed.remove(&page);
        self.ready.insert(page);
    }

    /// Record a failed thumbnail (it is not retried until reset).
    pub fn mark_failed(&mut self, page: u32) {
        let page = usize::try_from(page).unwrap_or(usize::MAX);
        self.in_flight.remove(&page);
        self.failed.insert(page);
    }

    /// Allow a failed page to be requested again.
    pub fn retry(&mut self, page: u32) {
        let page = usize::try_from(page).unwrap_or(usize::MAX);
        self.failed.remove(&page);
        self.scan_cursor = self.scan_cursor.min(page.max(1));
    }
}

fn as_page_number(page: usize) -> u32 {
    u32::try_from(page).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_THUMBNAIL_BATCH, ThumbnailModel};

    #[test]
    fn requests_are_bounded_and_progress() {
        let mut model = ThumbnailModel::new(2000);
        assert_eq!(model.page_count(), 2000);
        assert!(!model.is_complete());
        let first = model.request(DEFAULT_THUMBNAIL_BATCH);
        assert_eq!(first.len(), DEFAULT_THUMBNAIL_BATCH);
        assert_eq!(first, vec![1, 2]);
        for page in first {
            model.mark_ready(page);
        }
        assert_eq!(model.ready_count(), 2);
        assert!(model.progress() > 0.0);
        assert!(model.progress() < 0.01);
        // In-flight pages are not handed out twice.
        let second = model.request(1);
        assert_eq!(second, vec![3]);
        let again = model.request(1);
        assert_eq!(again, vec![4], "page 3 is still in flight");
        model.mark_ready(3);
        let later = model.request(10);
        assert_eq!(later.len(), 10);
        for page in later {
            model.mark_ready(page);
        }
        assert_eq!(model.ready_count(), 13);
    }

    #[test]
    fn visible_pages_come_first() {
        let mut model = ThumbnailModel::new(500);
        model.set_visible(100, 104);
        let batch = model.request(3);
        assert_eq!(batch, vec![100, 101, 102]);
        model.clear_visible();
        let rest = model.request(3);
        assert_eq!(rest, vec![1, 2, 3], "scan resumes from the start");
    }

    #[test]
    fn failures_are_tracked_and_retryable() {
        let mut model = ThumbnailModel::new(3);
        model.mark_failed(2);
        assert!(model.is_failed(2));
        assert_eq!(model.request(2), vec![1, 3]);
        model.retry(2);
        assert!(!model.is_failed(2));
        assert!(model.request(4).contains(&2));
    }

    #[test]
    fn batch_limit_is_capped() {
        let mut model = ThumbnailModel::new(1000);
        assert_eq!(model.request(10_000).len(), 64);
    }

    #[test]
    fn completion_accounts_for_failures() {
        let mut model = ThumbnailModel::new(2);
        model.mark_ready(1);
        model.mark_failed(2);
        assert!(model.is_complete());
        assert!((model.progress() - 1.0).abs() < f32::EPSILON);
        let empty = ThumbnailModel::new(0);
        assert!(empty.is_complete());
        assert!((empty.progress() - 1.0).abs() < f32::EPSILON);
    }
}
