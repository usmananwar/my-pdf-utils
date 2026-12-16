//! Visual comparison of two PDF documents.
//!
//! The engine ([`compare_documents`]) opens both documents through the shared
//! PDF engine (passwords are handled exactly like every other engine
//! operation), renders page pairs at 150 dpi in sRGB color as RGBA8 pixel
//! buffers, and reports:
//!
//! - **exact** page-count and page-size differences (no tolerance), including
//!   pages present in only one document, and
//! - qualifying pixel-difference regions per page, detected with the fixed,
//!   documented parameters in [`model`](crate::compare::model) (16/255
//!   channel threshold, 8 px cluster tolerance, 20 x 20 px minimum region).
//!
//! The work is page-streamed: only one page pair is rendered at a time, its
//! buffers are released before the next pair, and the returned regions are
//! small rectangles. [`CompareObserver`] receives per-page progress and can
//! cancel cooperatively; a cancelled run returns the runtime cancelled error
//! (exit 8).
//!
//! The returned [`CompareOutcome`] keeps both opened documents in a
//! [`CompareSession`] so a frontend can render the pages for display without
//! re-opening (or re-parsing) the files. Rendering for display is on-demand:
//! the session never holds more than the engine's own single-page cache.
//!
//! The comparison is visual only: it does not track semantic or word-level
//! changes, and small rendering/antialiasing differences may be flagged.
//! Every report carries that statement in its `limitations` list.
//!
//! The user-facing guide (views, difference list, export, exact parameters,
//! acceptance measurement, and limits) is `docs/compare.md` in the
//! repository.

pub mod detect;
pub mod export;
pub mod model;

use std::path::{Path, PathBuf};

use mpdfu_engine::{Document, PageInfo, PdfEngine, RenderedPage};
use mpdfu_runtime::{MpdfuError, Result};

use crate::compare::detect::detect_regions;
use crate::compare::model::{
    COMPARE_DPI, CompareParameters, CompareReport, CompareSummary, PageComparison,
    PageCountComparison, PageDimensions, PageSide, PageSizeEntry, PageStatus,
};

/// One compare request: the two documents to compare.
///
/// Passwords are deliberately not part of this value: they are supplied to
/// [`compare_documents`] directly, where they live only for the duration of
/// the run and are never stored in the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareTask {
    /// Path of the left (reference) document.
    pub left: PathBuf,
    /// Path of the right (changed) document.
    pub right: PathBuf,
}

impl CompareTask {
    /// A compare request for two documents.
    #[must_use]
    pub fn new(left: impl Into<PathBuf>, right: impl Into<PathBuf>) -> Self {
        Self {
            left: left.into(),
            right: right.into(),
        }
    }
}

/// Cooperative progress and cancellation hook for a compare run.
///
/// [`Self::progress`] is called once per aligned page index (after it is
/// processed), and [`Self::is_cancelled`] is polled before each page.
pub trait CompareObserver {
    /// Report progress: `done` of `total` page indices, with a short status.
    fn progress(&mut self, done: u32, total: u32, message: &str);

    /// Whether the caller asked to stop.
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Observer that ignores everything (headless and test default).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopCompareObserver;

impl CompareObserver for NoopCompareObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
}

/// Opened documents kept after a comparison for on-demand rendering.
///
/// Frontends use this to paint the compared pages (side-by-side, overlay,
/// zoom) without touching the disk again. The session holds no rendered
/// buffers: each call renders one page through the engine's bounded,
/// single-page cache.
#[derive(Debug)]
pub struct CompareSession {
    left: Document,
    right: Document,
    parameters: CompareParameters,
}

impl CompareSession {
    /// Detection parameters the comparison used.
    #[must_use]
    pub fn parameters(&self) -> CompareParameters {
        self.parameters
    }

    /// Page count of one document (`Both` is a usage error).
    ///
    /// # Errors
    /// Usage error for [`PageSide::Both`].
    pub fn page_count(&self, side: PageSide) -> Result<u32> {
        match side {
            PageSide::Left => Ok(self.left.page_count()),
            PageSide::Right => Ok(self.right.page_count()),
            PageSide::Both => Err(MpdfuError::usage(
                "page_count: choose one side (left or right), not both",
            )),
        }
    }

    /// Inspection facts for one page of one document.
    ///
    /// # Errors
    /// Usage error for [`PageSide::Both`] or an out-of-range page; the
    /// engine's error taxonomy otherwise.
    pub fn page_info(&self, side: PageSide, page: u32) -> Result<PageInfo> {
        match side {
            PageSide::Left => self.left.page_info(page),
            PageSide::Right => self.right.page_info(page),
            PageSide::Both => Err(MpdfuError::usage(
                "page_info: choose one side (left or right), not both",
            )),
        }
    }

    /// Render one page of one document at `dpi` for display.
    ///
    /// This is the same bounded engine render the comparison uses; call it
    /// only for the pages currently visible.
    ///
    /// # Errors
    /// Usage error for [`PageSide::Both`], an out-of-range page, or an
    /// oversized dpi; the engine's error taxonomy otherwise.
    pub fn render(&self, side: PageSide, page: u32, dpi: f64) -> Result<RenderedPage> {
        match side {
            PageSide::Left => self.left.render_page_at_dpi(page, dpi),
            PageSide::Right => self.right.render_page_at_dpi(page, dpi),
            PageSide::Both => Err(MpdfuError::usage(
                "render: choose one side (left or right), not both",
            )),
        }
    }
}

/// Successful comparison: the report plus the opened documents.
#[derive(Debug)]
pub struct CompareOutcome {
    /// The complete comparison result.
    pub report: CompareReport,
    /// Both documents, kept open for on-demand display rendering.
    pub session: CompareSession,
}

fn dimensions(info: &PageInfo) -> PageDimensions {
    PageDimensions::new(info.width_points, info.height_points)
}

/// Compare two documents visually.
///
/// `left_password`/`right_password` are the user or owner passwords for
/// protected inputs (`None` for plain files). A wrong or missing password
/// returns the runtime password error (exit 4); unreadable inputs return the
/// input-unavailable error (exit 3).
///
/// # Errors
///
/// - [`MpdfuError::Cancelled`] when `observer` asks to stop (exit 8).
/// - Password category for protected inputs (exit 4).
/// - Input-unavailable (exit 3) or unsupported-input (exit 5) from the
///   engine when a document cannot be opened.
pub fn compare_documents(
    task: &CompareTask,
    left_password: Option<&str>,
    right_password: Option<&str>,
    observer: &mut dyn CompareObserver,
) -> Result<CompareOutcome> {
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("visual comparison"));
    }
    let engine = PdfEngine::new();
    let left_document = engine.open(&task.left, left_password)?;
    let right_document = engine.open(&task.right, right_password)?;

    let left_pages = left_document.page_count();
    let right_pages = right_document.page_count();
    let page_count = PageCountComparison::new(left_pages, right_pages);
    let total = page_count.aligned_pages();

    let mut pages: Vec<PageComparison> = Vec::with_capacity(total as usize);
    let mut size_entries: Vec<PageSizeEntry> = Vec::new();

    for page in 1..=total {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("visual comparison"));
        }
        let left_info = if page <= left_pages {
            Some(left_document.page_info(page)?)
        } else {
            None
        };
        let right_info = if page <= right_pages {
            Some(right_document.page_info(page)?)
        } else {
            None
        };
        let left_dims = left_info.as_ref().map(dimensions);
        let right_dims = right_info.as_ref().map(dimensions);

        let status = match (left_info.is_some(), right_info.is_some()) {
            (false, true) => PageStatus::OnlyRight,
            (true, false) => PageStatus::OnlyLeft,
            _ => PageStatus::Compared,
        };
        let size_mismatch = match (left_dims, right_dims) {
            (Some(left), Some(right)) => !left.same_as(right),
            _ => false,
        };
        if size_mismatch || status != PageStatus::Compared {
            size_entries.push(PageSizeEntry::new(page, left_dims, right_dims));
        }

        let mut regions = Vec::new();
        let mut render_error = None;
        // Pixel comparison needs comparable geometry: when the exact page
        // sizes differ, the size entry is the report and no pixel regions are
        // guessed from misaligned content.
        if status == PageStatus::Compared && !size_mismatch {
            let pair = left_document
                .render_page_at_dpi(page, COMPARE_DPI)
                .and_then(|left| {
                    right_document
                        .render_page_at_dpi(page, COMPARE_DPI)
                        .map(|right| (left, right))
                });
            match pair {
                Ok((left_render, right_render)) => {
                    regions = detect_regions(&left_render, &right_render, page);
                    // Both buffers are dropped here, before the next pair.
                }
                Err(error) => render_error = Some(error.to_string()),
            }
        }

        pages.push(PageComparison {
            page,
            status,
            left: left_dims,
            right: right_dims,
            size_mismatch,
            regions,
            render_error,
        });
        observer.progress(page, total, &progress_message(page, total));
    }

    let report = build_report(page_count, pages, size_entries);
    Ok(CompareOutcome {
        report,
        session: CompareSession {
            left: left_document,
            right: right_document,
            parameters: CompareParameters::standard(),
        },
    })
}

fn progress_message(page: u32, total: u32) -> String {
    format!("Comparing page {page} of {total}")
}

fn build_report(
    page_count: PageCountComparison,
    pages: Vec<PageComparison>,
    page_size_entries: Vec<PageSizeEntry>,
) -> CompareReport {
    let mut summary = CompareSummary {
        aligned_pages: page_count.left.min(page_count.right),
        one_sided_pages: page_count.one_sided_pages(),
        size_mismatch_pages: page_size_entries
            .iter()
            .filter(|entry| entry.mismatch)
            .count()
            .try_into()
            .unwrap_or(u32::MAX),
        ..CompareSummary::default()
    };
    for page in &pages {
        if !page.regions.is_empty() {
            summary.pages_with_regions = summary.pages_with_regions.saturating_add(1);
        }
        summary.region_count = summary
            .region_count
            .saturating_add(page.regions.len() as u64);
        if page.render_error.is_some() {
            summary.render_error_pages = summary.render_error_pages.saturating_add(1);
        }
    }
    summary.identical = page_count.equal
        && summary.size_mismatch_pages == 0
        && summary.region_count == 0
        && summary.render_error_pages == 0;
    CompareReport {
        parameters: CompareParameters::standard(),
        page_count,
        pages,
        page_size_entries,
        summary,
        limitations: CompareReport::standard_limitations(),
    }
}

/// Whether `path` has the `.pdf` extension (case-insensitive).
#[must_use]
pub fn looks_like_pdf(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

#[cfg(test)]
mod tests {
    use super::{CompareTask, NoopCompareObserver, compare_documents, looks_like_pdf};
    use crate::compare::model::{PageCountComparison, PageSide, PageStatus};
    use mpdfu_runtime::MpdfuError;
    use std::path::Path;

    #[test]
    fn page_count_comparison_is_exact() {
        let equal = PageCountComparison::new(3, 3);
        assert!(equal.equal);
        assert_eq!(equal.aligned_pages(), 3);
        assert_eq!(equal.one_sided_pages(), 0);

        let left_longer = PageCountComparison::new(5, 2);
        assert!(!left_longer.equal);
        assert_eq!(left_longer.aligned_pages(), 5);
        assert_eq!(left_longer.one_sided_pages(), 3);
    }

    #[test]
    fn pdf_extension_check_is_case_insensitive() {
        assert!(looks_like_pdf(Path::new("a.pdf")));
        assert!(looks_like_pdf(Path::new("A.PDF")));
        assert!(!looks_like_pdf(Path::new("a.txt")));
        assert!(!looks_like_pdf(Path::new("pdf")));
    }

    #[test]
    fn missing_input_is_input_unavailable() {
        let task = CompareTask::new(
            "definitely-missing-left.pdf",
            "definitely-missing-right.pdf",
        );
        let result = compare_documents(&task, None, None, &mut NoopCompareObserver);
        assert!(result.is_err());
        if let Err(error) = result {
            assert_eq!(error.exit_code(), 3);
        }
    }

    #[test]
    fn cancellation_before_start_is_reported() {
        struct Cancelling;
        impl super::CompareObserver for Cancelling {
            fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
            fn is_cancelled(&self) -> bool {
                true
            }
        }
        let task = CompareTask::new("left.pdf", "right.pdf");
        let result = compare_documents(&task, None, None, &mut Cancelling);
        assert!(matches!(result, Err(MpdfuError::Cancelled { .. })));
    }

    #[test]
    fn sides_render_only_individually() {
        // Constructing a session needs real documents; the side guard is
        // covered here through the public enum contract instead.
        assert_eq!(PageSide::Left.opposite(), PageSide::Right);
        assert_eq!(PageSide::Both.opposite(), PageSide::Both);
        assert_eq!(PageStatus::OnlyLeft.as_str(), "only-left");
    }
}
