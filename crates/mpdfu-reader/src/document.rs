//! One document handle over the PDF, ePub, and comic readers.
//!
//! Formats are detected from content first (see [`crate::format`]): PDF
//! header, ZIP container (ePub by extension, comic otherwise), or RAR
//! (comic, read through a separate local helper). Every variant exposes the same
//! small reading surface - title, unit count, outline, search, and the
//! format-specific rendering hooks - so the GUI has one session type.

use std::path::Path;

use mpdfu_engine::{Document as EngineDocument, OutlineEntry, PageBox, RenderedPage};
use mpdfu_runtime::{MpdfuError, Result};

use crate::comic::ComicReader;
use crate::epub::EpubReader;
use crate::format::{ReaderFormat, detect_format};
use crate::links::ReaderLink;
use crate::outline::OutlineTree;
use crate::pdf::{PdfReader, ResolvedLink};
use crate::search::{SearchOptions, SearchResults};

/// One opened document of any supported format.
#[allow(
    clippy::large_enum_variant,
    reason = "a session holds at most one document; the PDF session dominates and boxing it would complicate every match for no memory win"
)]
#[derive(Debug)]
pub enum ReaderDocument {
    /// PDF document.
    Pdf(PdfReader),
    /// Reflowable ePub book.
    Epub(EpubReader),
    /// Comic archive.
    Comic(ComicReader),
}

impl ReaderDocument {
    /// Open a document, detecting its format and using `password` for
    /// protected PDFs.
    ///
    /// # Errors
    /// Missing/unreadable input (exit 3); PDF password problems (exit 4);
    /// protected or unsupported content (exit 5).
    pub fn open(path: &Path, password: Option<&str>) -> Result<Self> {
        let head = read_head(path)?;
        match detect_format(path, &head) {
            Some(ReaderFormat::Pdf) => Ok(Self::Pdf(PdfReader::open(path, password)?)),
            Some(ReaderFormat::Epub) => Ok(Self::Epub(EpubReader::open(path)?)),
            Some(ReaderFormat::ComicZip | ReaderFormat::ComicRar) => {
                Ok(Self::Comic(ComicReader::open(path)?))
            }
            None => Err(MpdfuError::unsupported(
                "unrecognised document format; the reader opens PDF, ePub, CBZ comics, and CBR comics through a local archive helper",
            )),
        }
    }

    /// Format of the opened document.
    #[must_use]
    pub fn format(&self) -> ReaderFormat {
        match self {
            Self::Pdf(_) => ReaderFormat::Pdf,
            Self::Epub(_) => ReaderFormat::Epub,
            Self::Comic(comic) => comic.format(),
        }
    }

    /// Display title.
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::Pdf(pdf) => pdf
                .title()
                .map(str::to_owned)
                .or_else(|| {
                    pdf.document()
                        .source_path()
                        .and_then(Path::file_stem)
                        .map(|stem| stem.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "PDF".to_owned()),
            Self::Epub(epub) => epub.title().to_owned(),
            Self::Comic(comic) => comic.title().to_owned(),
        }
    }

    /// Version label for the header (PDF version or ePub package version).
    #[must_use]
    pub fn version_label(&self) -> Option<String> {
        match self {
            Self::Pdf(pdf) => Some(format!("PDF {}", pdf.pdf_version())),
            Self::Epub(epub) => Some(format!("ePub {}", epub.version())),
            Self::Comic(_) => None,
        }
    }

    /// Number of reading units: PDF pages, ePub chapters, comic pages.
    #[must_use]
    pub fn page_count(&self) -> usize {
        match self {
            Self::Pdf(pdf) => usize::try_from(pdf.page_count()).unwrap_or(usize::MAX),
            Self::Epub(epub) => epub.chapter_count(),
            Self::Comic(comic) => comic.page_count(),
        }
    }

    /// English unit name for the page indicator.
    #[must_use]
    pub fn unit_name(&self) -> &'static str {
        match self {
            Self::Pdf(_) | Self::Comic(_) => "page",
            Self::Epub(_) => "chapter",
        }
    }

    /// Whether units render as pages (PDF) rather than text or images.
    #[must_use]
    pub fn is_paged(&self) -> bool {
        matches!(self, Self::Pdf(_))
    }

    /// Effective page size in points for paged documents.
    #[must_use]
    pub fn page_size(&self, page: usize) -> Option<(f64, f64)> {
        match self {
            Self::Pdf(pdf) => u32::try_from(page)
                .ok()
                .and_then(|page| pdf.page_size(page).ok()),
            Self::Epub(_) | Self::Comic(_) => None,
        }
    }

    /// Render one PDF page.
    ///
    /// # Errors
    /// Engine render errors.
    pub fn render_page(&self, page: usize, dpi: f64) -> Result<RenderedPage> {
        match self {
            Self::Pdf(pdf) => match u32::try_from(page) {
                Ok(page) => pdf.render(page, dpi),
                Err(_) => Err(MpdfuError::usage("page number does not fit the engine")),
            },
            Self::Epub(_) | Self::Comic(_) => {
                Err(MpdfuError::usage("only PDF documents render as pages"))
            }
        }
    }

    /// Outline/bookmark tree. ePub TOC entries map to chapters; comics have
    /// none.
    #[must_use]
    pub fn outline(&self) -> OutlineTree {
        match self {
            Self::Pdf(pdf) => pdf.outline(),
            Self::Epub(epub) => OutlineTree::from_entries(
                &epub
                    .toc()
                    .iter()
                    .map(|entry| OutlineEntry {
                        title: entry.label.clone(),
                        page_number: entry
                            .chapter
                            .and_then(|chapter| u32::try_from(chapter + 1).ok()),
                        level: entry.level.max(1),
                    })
                    .collect::<Vec<_>>(),
            ),
            Self::Comic(_) => OutlineTree::default(),
        }
    }

    /// Search the document.
    #[must_use]
    pub fn search(
        &self,
        query: &str,
        options: &SearchOptions,
        current_page: usize,
    ) -> SearchResults {
        match self {
            Self::Pdf(pdf) => pdf.search(query, options, current_page),
            Self::Epub(epub) => epub.search(query, options, current_page),
            Self::Comic(_) => SearchResults::new(),
        }
    }

    /// Resolved link annotations of one page (PDF only).
    #[must_use]
    pub fn links(&self, page: usize) -> Vec<ResolvedLink> {
        match self {
            Self::Pdf(pdf) => u32::try_from(page)
                .map(|page| pdf.links(page))
                .unwrap_or_default(),
            Self::Epub(_) | Self::Comic(_) => Vec::new(),
        }
    }

    /// Text of one ePub chapter (0-based) for the reading view.
    #[must_use]
    pub fn chapter_text(&self, index: usize) -> Option<&str> {
        match self {
            Self::Epub(epub) => epub.chapter_text(index),
            _ => None,
        }
    }

    /// Chapter title of one ePub chapter (0-based).
    #[must_use]
    pub fn chapter_title(&self, index: usize) -> Option<&str> {
        match self {
            Self::Epub(epub) => epub
                .chapters()
                .get(index)
                .map(|chapter| chapter.title.as_str()),
            _ => None,
        }
    }

    /// Image bytes of one comic page (0-based).
    ///
    /// # Errors
    /// Archive errors for a missing or protected entry.
    pub fn comic_page_bytes(&mut self, index: usize) -> Result<Vec<u8>> {
        match self {
            Self::Comic(comic) => comic.page_bytes(index),
            _ => Err(MpdfuError::usage("only comic archives have image pages")),
        }
    }

    /// Underlying engine document for PDF printing.
    #[must_use]
    pub fn engine_document(&self) -> Option<&EngineDocument> {
        match self {
            Self::Pdf(pdf) => Some(pdf.document()),
            _ => None,
        }
    }

    /// Underlying engine document for preparing a print job.
    pub fn engine_document_mut(&mut self) -> Option<&mut EngineDocument> {
        match self {
            Self::Pdf(pdf) => Some(pdf.document_mut()),
            _ => None,
        }
    }

    /// Highlight rectangles resolved for one page, from the current search
    /// or links.
    #[must_use]
    pub fn link_rects(&self, page: usize) -> Vec<(PageBox, ReaderLink)> {
        self.links(page)
            .into_iter()
            .filter_map(|link| link.rect.map(|rect| (rect, link.link)))
            .collect()
    }
}

fn read_head(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let mut file = std::fs::File::open(path).map_err(|err| MpdfuError::input_io(path, &err))?;
    let mut head = vec![0u8; 16];
    let mut read = 0usize;
    while read < head.len() {
        match file.read(&mut head[read..]) {
            Ok(0) => break,
            Ok(count) => read += count,
            Err(err) => return Err(MpdfuError::input_io(path, &err)),
        }
    }
    head.truncate(read);
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::ReaderDocument;
    use crate::format::ReaderFormat;
    use crate::search::SearchOptions;
    use std::path::Path;
    use std::time::Instant;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn write_pdf(dir: &Path) -> TestResult<std::path::PathBuf> {
        let mut doc = crate::test_support::outline_document()?;
        let bytes = doc.to_bytes()?;
        let path = dir.join("fixture.pdf");
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    #[test]
    fn opens_a_pdf_and_exposes_the_reading_surface() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path())?;
        let document = ReaderDocument::open(&path, None)?;
        assert_eq!(document.format(), ReaderFormat::Pdf);
        assert!(document.is_paged());
        assert_eq!(document.unit_name(), "page");
        assert_eq!(document.page_count(), 2);
        assert!(
            document
                .version_label()
                .is_some_and(|label| label.starts_with("PDF "))
        );
        assert!(document.page_size(1).is_some());
        let results = document.search("link", &SearchOptions::default(), 1);
        assert!(!results.is_empty());
        assert!(!document.links(1).is_empty());
        assert!(!document.outline().is_empty());
        assert!(document.render_page(1, 72.0).is_ok());
        assert!(document.chapter_text(0).is_none());
        Ok(())
    }

    /// Benchmark hook, ignored during normal CI. The hardening harness sets
    /// `MPDFU_BENCH_PDF` and runs this test in release mode to time engine open,
    /// first-page render and whole-document search on a generated envelope.
    /// All timings are printed as `BENCH_*` lines for the harness to parse.
    #[test]
    #[ignore = "benchmark: run explicitly with MPDFU_BENCH_PDF set"]
    fn bench_envelope_open_render_and_search() -> TestResult<()> {
        let path = std::env::var("MPDFU_BENCH_PDF")?;
        let path = Path::new(&path);
        let started = Instant::now();
        let document = ReaderDocument::open(path, None)?;
        let open_s = started.elapsed().as_secs_f64();
        let mut first_page = Vec::with_capacity(3);
        for _ in 0..3 {
            let started = Instant::now();
            let _ = document.render_page(1, 150.0)?;
            first_page.push(started.elapsed().as_secs_f64());
        }
        let mut search = Vec::with_capacity(3);
        let mut hits = 0;
        for _ in 0..3 {
            let started = Instant::now();
            let results = document.search("Envelope page", &SearchOptions::default(), 1);
            search.push(started.elapsed().as_secs_f64());
            hits = results.len();
        }
        first_page.sort_by(f64::total_cmp);
        search.sort_by(f64::total_cmp);
        println!("BENCH_OPEN_SECONDS={open_s:.6}");
        println!("BENCH_FIRST_PAGE_SECONDS={:.6}", first_page[1]);
        println!("BENCH_FIRST_PAGE_MAX_SECONDS={:.6}", first_page[2]);
        println!("BENCH_SEARCH_SECONDS={:.6}", search[1]);
        println!("BENCH_SEARCH_MAX_SECONDS={:.6}", search[2]);
        println!("BENCH_SEARCH_HITS={hits}");
        println!("BENCH_PAGES={}", document.page_count());
        Ok(())
    }

    /// E-1 budget hook: measure open + render of the first page as one
    /// timed section. The hardening harness runs this once per envelope
    /// fixture (500 MB and 2,000 pages) and reads the `BENCH_E1_*` lines.
    /// Ignored during normal CI.
    #[test]
    #[ignore = "benchmark: run explicitly with MPDFU_BENCH_PDF set"]
    fn bench_open_plus_first_page() -> TestResult<()> {
        let path = std::env::var("MPDFU_BENCH_PDF")?;
        let path = Path::new(&path);
        let mut samples: Vec<(f64, f64, f64)> = Vec::with_capacity(3);
        let mut pages = 0;
        for _ in 0..3 {
            let started = Instant::now();
            let document = ReaderDocument::open(path, None)?;
            let open_s = started.elapsed().as_secs_f64();
            let started = Instant::now();
            let _ = document.render_page(1, 150.0)?;
            let first_page_s = started.elapsed().as_secs_f64();
            pages = document.page_count();
            samples.push((open_s, first_page_s, open_s + first_page_s));
        }
        samples.sort_by(|left, right| left.2.total_cmp(&right.2));
        let (open_s, first_page_s, sum_s) = samples[2];
        println!("BENCH_E1_OPEN_S={open_s:.6}");
        println!("BENCH_E1_FIRST_PAGE_S={first_page_s:.6}");
        println!("BENCH_E1_SUM_S={sum_s:.6}");
        println!("BENCH_E1_SUM_MAX_S={sum_s:.6}");
        println!("BENCH_E1_PAGES={pages}");
        Ok(())
    }

    #[test]
    fn password_protected_pdf_asks_for_the_password() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut doc = crate::test_support::text_document(&["protected"])?;
        let bytes = crate::test_support::encrypted_bytes(&mut doc, "reader-pass")?;
        let path = dir.path().join("protected.pdf");
        std::fs::write(&path, bytes)?;
        let error = ReaderDocument::open(&path, None)
            .map(|_| ())
            .err()
            .ok_or("expected a password error")?;
        assert_eq!(
            error.category(),
            mpdfu_runtime::error::ErrorCategory::Password
        );
        let wrong = ReaderDocument::open(&path, Some("wrong"))
            .map(|_| ())
            .err()
            .ok_or("expected a password error")?;
        assert_eq!(
            wrong.category(),
            mpdfu_runtime::error::ErrorCategory::Password
        );
        let opened = ReaderDocument::open(&path, Some("reader-pass"))?;
        assert_eq!(opened.page_count(), 1);
        Ok(())
    }

    #[test]
    fn unknown_formats_are_rejected() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, b"just words")?;
        assert!(ReaderDocument::open(&path, None).is_err());
        let missing = dir.path().join("missing.pdf");
        let error = ReaderDocument::open(&missing, None)
            .map(|_| ())
            .err()
            .ok_or("expected an input error")?;
        assert_eq!(error.exit_code(), 3);
        Ok(())
    }

    #[test]
    fn epub_document_maps_chapters_and_toc() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let bytes = crate::test_support::epub_fixture(false)?;
        let path = dir.path().join("book.epub");
        std::fs::write(&path, bytes)?;
        let document = ReaderDocument::open(&path, None)?;
        assert_eq!(document.format(), ReaderFormat::Epub);
        assert_eq!(document.unit_name(), "chapter");
        assert_eq!(document.page_count(), 2);
        assert!(document.chapter_text(0).is_some());
        assert!(document.chapter_title(0).is_some());
        assert!(!document.outline().is_empty());
        assert!(document.page_size(1).is_none());
        assert!(document.render_page(1, 72.0).is_err());
        Ok(())
    }

    #[test]
    fn comic_document_reads_pages() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let bytes = crate::test_support::cbz_fixture()?;
        let path = dir.path().join("comic.cbz");
        std::fs::write(&path, bytes)?;
        let mut document = ReaderDocument::open(&path, None)?;
        assert_eq!(document.format(), ReaderFormat::ComicZip);
        assert_eq!(document.page_count(), 2);
        assert!(document.comic_page_bytes(0).is_ok());
        assert!(document.comic_page_bytes(9).is_err());
        assert!(
            document
                .search("x", &SearchOptions::default(), 1)
                .is_empty()
        );
        assert!(document.outline().is_empty());
        Ok(())
    }

    #[test]
    fn cbr_document_reads_pages_in_natural_order() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("comic.cbr");
        std::fs::write(&path, crate::test_support::rar5_fixture()?)?;
        let mut document = ReaderDocument::open(&path, None)?;
        assert_eq!(document.format(), ReaderFormat::ComicRar);
        assert_eq!(document.unit_name(), "page");
        assert_eq!(document.page_count(), 3);
        assert!(document.comic_page_bytes(0).is_ok());
        assert!(document.comic_page_bytes(9).is_err());
        assert!(document.outline().is_empty());
        Ok(())
    }
}
