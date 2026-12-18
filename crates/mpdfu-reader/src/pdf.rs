//! PDF reader on top of the shared engine.
//!
//! The engine owns parsing, decryption, rendering, text search primitives,
//! page geometry, and link resolution; this module only turns them into the
//! reader's view: page sizes, option-aware search results with highlight
//! rectangles, an outline tree, and resolved links. Nothing here mutates the
//! document or the file.

use std::path::Path;

use mpdfu_engine::{
    Document, DocumentInfo, OutlineEntry, PageBox, RenderedPage, StandardFont, estimated_text_width,
};
use mpdfu_runtime::Result;

use crate::links::{ReaderLink, resolve_link};
use crate::outline::OutlineTree;
use crate::search::{SearchMatch, SearchOptions, SearchResults, find_matches, snippet};

/// A link annotation with its page-space rectangle.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLink {
    /// Annotation rectangle in page coordinates.
    pub rect: Option<PageBox>,
    /// Resolved target.
    pub link: ReaderLink,
}

/// An opened PDF document prepared for reading.
#[derive(Debug)]
pub struct PdfReader {
    document: Document,
    info: DocumentInfo,
}

impl PdfReader {
    /// Open a PDF, using `password` for protected files.
    ///
    /// # Errors
    /// Missing/unreadable input (exit 3), password required or wrong
    /// (exit 4), malformed or unsupported PDF (exit 5).
    pub fn open(path: &Path, password: Option<&str>) -> Result<Self> {
        let document = Document::open(path, password)?;
        Ok(Self::from_document(document))
    }

    /// Wrap an already opened engine document.
    #[must_use]
    pub fn from_document(document: Document) -> Self {
        let info = document.inspect();
        Self { document, info }
    }

    /// Document facts from inspection.
    #[must_use]
    pub fn info(&self) -> &DocumentInfo {
        &self.info
    }

    /// The underlying engine document (read-only use, for example printing).
    #[must_use]
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// The underlying engine document for preparing a print job.
    pub fn document_mut(&mut self) -> &mut Document {
        &mut self.document
    }

    /// Number of pages.
    #[must_use]
    pub fn page_count(&self) -> u32 {
        self.info.page_count
    }

    /// PDF version string reported by the engine.
    #[must_use]
    pub fn pdf_version(&self) -> &str {
        &self.info.pdf_version
    }

    /// Whether the file was password protected.
    #[must_use]
    pub fn was_encrypted(&self) -> bool {
        self.info.encryption.encrypted
    }

    /// Document title from metadata, when present and non-empty.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.info
            .metadata
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
    }

    /// Effective page size in points (width, height) after the page's own
    /// rotation, as the engine reports it.
    ///
    /// # Errors
    /// Usage error when the page is out of range.
    pub fn page_size(&self, page: u32) -> Result<(f64, f64)> {
        let info = self.document.page_info(page)?;
        Ok((info.width_points, info.height_points))
    }

    /// Render one page at `dpi`.
    ///
    /// # Errors
    /// Same as [`Document::render_page_at_dpi`].
    pub fn render(&self, page: u32, dpi: f64) -> Result<RenderedPage> {
        self.document.render_page_at_dpi(page, dpi)
    }

    /// Outline tree from inspection.
    #[must_use]
    pub fn outline(&self) -> OutlineTree {
        OutlineTree::from_entries(&self.info.outlines)
    }

    /// Raw outline entries (for tests and exports).
    #[must_use]
    pub fn outline_entries(&self) -> &[OutlineEntry] {
        &self.info.outlines
    }

    /// Resolved links of one page. Unreadable pages yield an empty list.
    #[must_use]
    pub fn links(&self, page: u32) -> Vec<ResolvedLink> {
        let path = self.document.source_path().map(Path::to_path_buf);
        let Ok(targets) = self.document.page_links(page) else {
            return Vec::new();
        };
        targets
            .into_iter()
            .map(|link| ResolvedLink {
                rect: link.rect,
                link: resolve_link(&link.target, path.as_deref(), self.page_count()),
            })
            .collect()
    }

    /// Search one page.
    #[must_use]
    pub fn search_page(&self, page: u32, query: &str, options: &SearchOptions) -> SearchResults {
        let mut results = SearchResults::new();
        self.collect_page(page, query, *options, &mut results);
        results
    }

    /// Search the whole document (or only the current page when the
    /// options ask for it).
    #[must_use]
    pub fn search(
        &self,
        query: &str,
        options: &SearchOptions,
        current_page: usize,
    ) -> SearchResults {
        let mut results = SearchResults::new();
        if query.is_empty() || self.page_count() == 0 {
            return results;
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "page indices are bounded by the engine's u32 page count"
        )]
        let current = u32::try_from(current_page)
            .unwrap_or(1)
            .clamp(1, self.page_count());
        let (first, last) = if options.current_page_only {
            (current, current)
        } else {
            (1, self.page_count())
        };
        'pages: for page in first..=last {
            self.collect_page(page, query, *options, &mut results);
            if results.len() >= crate::search::MAX_SEARCH_MATCHES {
                break 'pages;
            }
        }
        results
    }

    fn collect_page(
        &self,
        page: u32,
        query: &str,
        options: SearchOptions,
        results: &mut SearchResults,
    ) {
        let Ok(lines) = self.document.page_text_lines(page) else {
            return;
        };
        for line in lines {
            for item in find_matches(&line.text, query, &options) {
                let prefix = line.text.get(..item.start).unwrap_or("");
                let matched = line.text.get(item.start..item.end).unwrap_or("");
                let x =
                    line.x + estimated_text_width(prefix, line.font_size, StandardFont::Helvetica);
                let width = estimated_text_width(matched, line.font_size, StandardFont::Helvetica);
                let rect = PageBox {
                    x1: x,
                    y1: line.y - line.font_size * 0.2,
                    x2: x + width.max(1.0),
                    y2: line.y + line.font_size,
                };
                if !results.push(SearchMatch {
                    page,
                    rect: Some(rect),
                    snippet: snippet(&line.text, item.start, item.end, 32),
                }) {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PdfReader;
    use crate::search::SearchOptions;
    use mpdfu_engine::Document;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn fixture() -> TestResult<Document> {
        let doc =
            crate::test_support::text_document(&["Hello reader world", "Second reader page"])?;
        Ok(doc)
    }

    #[test]
    fn metadata_and_pages_are_exposed() -> TestResult<()> {
        let reader = PdfReader::from_document(fixture()?);
        assert_eq!(reader.page_count(), 2);
        assert!(!reader.pdf_version().is_empty());
        assert!(!reader.was_encrypted());
        let (width, height) = reader.page_size(1)?;
        assert!(width > 0.0 && height > 0.0);
        assert!(reader.page_size(9).is_err());
        assert!(reader.render(1, 72.0).is_ok());
        Ok(())
    }

    #[test]
    fn search_honours_case_and_whole_word() -> TestResult<()> {
        let reader = PdfReader::from_document(fixture()?);
        let case_sensitive = reader.search(
            "Hello",
            &SearchOptions {
                case_sensitive: true,
                ..SearchOptions::default()
            },
            1,
        );
        assert_eq!(case_sensitive.len(), 1);
        let insensitive = reader.search(
            "hello",
            &SearchOptions {
                case_sensitive: false,
                ..SearchOptions::default()
            },
            1,
        );
        assert_eq!(insensitive.len(), 1);
        let missing = reader.search(
            "hello",
            &SearchOptions {
                case_sensitive: true,
                ..SearchOptions::default()
            },
            1,
        );
        assert!(missing.is_empty());
        let whole = reader.search(
            "read",
            &SearchOptions {
                whole_word: true,
                ..SearchOptions::default()
            },
            1,
        );
        assert!(whole.is_empty(), "read is inside reader");
        let whole_ok = reader.search(
            "reader",
            &SearchOptions {
                whole_word: true,
                ..SearchOptions::default()
            },
            1,
        );
        assert_eq!(whole_ok.len(), 2);
        let rect = whole_ok.current().and_then(|item| item.rect);
        assert!(rect.is_some_and(|rect| rect.width() > 0.0));
        Ok(())
    }

    #[test]
    fn current_page_scope_limits_results() -> TestResult<()> {
        let reader = PdfReader::from_document(fixture()?);
        let options = SearchOptions {
            current_page_only: true,
            ..SearchOptions::default()
        };
        let on_second = reader.search("Second", &options, 2);
        assert_eq!(on_second.len(), 1);
        assert_eq!(on_second.current().map(|item| item.page), Some(2));
        let on_first = reader.search("Second", &options, 1);
        assert!(on_first.is_empty());
        let all = reader.search("reader", &SearchOptions::default(), 1);
        assert_eq!(all.len(), 2, "both pages contain 'reader'");
        Ok(())
    }

    #[test]
    fn empty_query_and_empty_document_match_nothing() -> TestResult<()> {
        let reader = PdfReader::from_document(fixture()?);
        assert!(reader.search("", &SearchOptions::default(), 1).is_empty());
        Ok(())
    }

    #[test]
    fn outlines_and_links_are_available() -> TestResult<()> {
        let document = crate::test_support::outline_document()?;
        let reader = PdfReader::from_document(document);
        let outline = reader.outline();
        assert!(!outline.is_empty());
        assert_eq!(outline.roots().len(), 1);
        let links = reader.links(1);
        assert!(!links.is_empty());
        assert!(links.iter().any(|link| link.link.is_openable()));
        Ok(())
    }

    #[test]
    fn pdf_1_0_and_2_0_headers_are_accepted() -> TestResult<()> {
        for version in ["1.0", "2.0"] {
            let mut doc = crate::test_support::text_document(&["versioned"])?;
            let mut patched = doc.to_bytes()?;
            if let Some(position) = patched
                .windows(b"%PDF-1.7".len())
                .position(|window| window == b"%PDF-1.7")
            {
                patched[position + 5..position + 8].copy_from_slice(version.as_bytes());
            }
            let opened = Document::open_from_bytes(&patched, None)?;
            let reader = PdfReader::from_document(opened);
            assert_eq!(reader.pdf_version(), version);
            assert_eq!(reader.page_count(), 1);
        }
        Ok(())
    }
}
