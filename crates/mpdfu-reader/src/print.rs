//! Print planning: page ranges, copies, orientation, paper, and building the
//! exact PDF that is handed to the operating system.
//!
//! The OS owns the final dialog. This module produces a page-ranged,
//! correctly oriented PDF so every platform prints the same selected pages,
//! and carries copies/paper for the platform command (see
//! [`crate::platform`]). Comic printing is out of scope and documented in
//! `docs/reader.md`.

use std::path::Path;

use mpdfu_engine::Document;
use mpdfu_runtime::{MpdfuError, Result};

/// Largest number of pages one print job may select.
pub const MAX_PRINT_PAGES: usize = 10_000;

/// Requested page orientation for the print job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintOrientation {
    /// Keep each page as it is.
    #[default]
    Auto,
    /// Force portrait sheets.
    Portrait,
    /// Force landscape sheets.
    Landscape,
}

impl PrintOrientation {
    /// All choices, in selector order.
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Auto, Self::Portrait, Self::Landscape]
    }
}

/// Requested paper size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintPaper {
    /// The printer's default.
    #[default]
    Auto,
    /// US Letter.
    Letter,
    /// US Legal.
    Legal,
    /// ISO A4.
    A4,
    /// ISO A3.
    A3,
    /// US Tabloid (11x17).
    Tabloid,
    /// US Executive.
    Executive,
}

impl PrintPaper {
    /// All paper choices, in selector order.
    #[must_use]
    pub const fn all() -> [Self; 7] {
        [
            Self::Auto,
            Self::Letter,
            Self::Legal,
            Self::A4,
            Self::A3,
            Self::Tabloid,
            Self::Executive,
        ]
    }

    /// CUPS media name, or `None` for the printer default.
    #[must_use]
    pub const fn lp_name(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Letter => Some("Letter"),
            Self::Legal => Some("Legal"),
            Self::A4 => Some("A4"),
            Self::A3 => Some("A3"),
            Self::Tabloid => Some("Tabloid"),
            Self::Executive => Some("Executive"),
        }
    }
}

/// One comma-separated range segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeSegment {
    Single(u32),
    Span { start: u32, end: Option<u32> },
}

/// A validated print page selection such as `1-3,5,7-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRange {
    segments: Vec<RangeSegment>,
}

impl Default for PageRange {
    fn default() -> Self {
        Self::all()
    }
}

impl PageRange {
    /// Every page.
    #[must_use]
    pub fn all() -> Self {
        Self {
            segments: vec![RangeSegment::Span {
                start: 1,
                end: None,
            }],
        }
    }

    /// Parse `1-3,5,7-`. An empty string means all pages. Ranges are 1-based
    /// and an open end means "through the last page".
    ///
    /// # Errors
    /// Usage error for an empty segment, a non-number, page 0, or a
    /// descending span.
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(Self::all());
        }
        let mut segments = Vec::new();
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(MpdfuError::usage(
                    "page ranges must not contain empty parts (for example 1-3,5)",
                ));
            }
            match part.split_once('-') {
                Some((start, end)) => {
                    let start = parse_page(start)?;
                    let end = if end.trim().is_empty() {
                        None
                    } else {
                        let end = parse_page(end)?;
                        if end < start {
                            return Err(MpdfuError::usage(format!(
                                "page range '{part}' ends before it starts"
                            )));
                        }
                        Some(end)
                    };
                    segments.push(RangeSegment::Span { start, end });
                }
                None => segments.push(RangeSegment::Single(parse_page(part)?)),
            }
        }
        if segments.is_empty() {
            return Err(MpdfuError::usage("no pages were selected"));
        }
        Ok(Self { segments })
    }

    /// Expand against a document with `page_count` pages.
    ///
    /// # Errors
    /// Usage error when a selected page is out of range or the selection is
    /// larger than [`MAX_PRINT_PAGES`].
    pub fn resolve(&self, page_count: u32) -> Result<Vec<u32>> {
        if page_count == 0 {
            return Err(MpdfuError::usage("there is nothing to print"));
        }
        let mut pages: Vec<u32> = Vec::new();
        for segment in &self.segments {
            let (start, end) = match *segment {
                RangeSegment::Single(page) => (page, page),
                RangeSegment::Span { start, end } => (start, end.unwrap_or(page_count)),
            };
            if start < 1 || start > page_count {
                return Err(MpdfuError::usage(format!(
                    "page {start} is out of range; the document has {page_count} page(s)"
                )));
            }
            if end > page_count {
                return Err(MpdfuError::usage(format!(
                    "page {end} is out of range; the document has {page_count} page(s)"
                )));
            }
            for page in start..=end {
                if !pages.contains(&page) {
                    pages.push(page);
                }
                if pages.len() > MAX_PRINT_PAGES {
                    return Err(MpdfuError::usage(format!(
                        "a print job may select at most {MAX_PRINT_PAGES} pages"
                    )));
                }
            }
        }
        Ok(pages)
    }

    /// Textual form for the UI (`1-3,5,7-`).
    #[must_use]
    pub fn display(&self) -> String {
        self.segments
            .iter()
            .map(|segment| match segment {
                RangeSegment::Single(page) => page.to_string(),
                RangeSegment::Span { start, end } => match end {
                    Some(end) => format!("{start}-{end}"),
                    None => format!("{start}-"),
                },
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn parse_page(text: &str) -> Result<u32> {
    let trimmed = text.trim();
    let page: u32 = trimmed
        .parse()
        .map_err(|_| MpdfuError::usage(format!("'{trimmed}' is not a page number")))?;
    if page == 0 {
        return Err(MpdfuError::usage("pages start at 1"));
    }
    Ok(page)
}

/// What one print job asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintTicket {
    pages: PageRange,
    copies: u32,
    orientation: PrintOrientation,
    paper: PrintPaper,
}

impl Default for PrintTicket {
    fn default() -> Self {
        Self {
            pages: PageRange::all(),
            copies: 1,
            orientation: PrintOrientation::Auto,
            paper: PrintPaper::Auto,
        }
    }
}

impl PrintTicket {
    /// The selected pages.
    #[must_use]
    pub fn pages(&self) -> &PageRange {
        &self.pages
    }

    /// Replace the page selection.
    pub fn set_pages(&mut self, pages: PageRange) {
        self.pages = pages;
    }

    /// Builder form of [`Self::set_pages`].
    #[must_use]
    pub fn with_pages(mut self, pages: PageRange) -> Self {
        self.pages = pages;
        self
    }

    /// Number of copies (clamped to `1..=999` when set).
    #[must_use]
    pub fn copies(&self) -> u32 {
        self.copies
    }

    /// Set copies, clamped to the supported range.
    pub fn set_copies(&mut self, copies: u32) {
        self.copies = copies.clamp(1, 999);
    }

    /// Builder form of [`Self::set_copies`].
    #[must_use]
    pub fn with_copies(mut self, copies: u32) -> Self {
        self.set_copies(copies);
        self
    }

    /// Requested orientation.
    #[must_use]
    pub fn orientation(&self) -> PrintOrientation {
        self.orientation
    }

    /// Set the orientation.
    pub fn set_orientation(&mut self, orientation: PrintOrientation) {
        self.orientation = orientation;
    }

    /// Builder form of [`Self::set_orientation`].
    #[must_use]
    pub fn with_orientation(mut self, orientation: PrintOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Requested paper.
    #[must_use]
    pub fn paper(&self) -> PrintPaper {
        self.paper
    }

    /// Set the paper size.
    pub fn set_paper(&mut self, paper: PrintPaper) {
        self.paper = paper;
    }

    /// Builder form of [`Self::set_paper`].
    #[must_use]
    pub fn with_paper(mut self, paper: PrintPaper) -> Self {
        self.paper = paper;
        self
    }

    /// Validate the ticket before any work happens.
    ///
    /// # Errors
    /// Usage error when copies are outside `1..=999`.
    pub fn validate(&self) -> Result<()> {
        if !(1..=999).contains(&self.copies) {
            return Err(MpdfuError::usage(format!(
                "copies must be between 1 and 999 (got {})",
                self.copies
            )));
        }
        Ok(())
    }

    /// Resolve the ticket against a document.
    ///
    /// # Errors
    /// Usage error for an invalid ticket or out-of-range page.
    pub fn plan(&self, page_count: u32) -> Result<PrintPlan> {
        self.validate()?;
        Ok(PrintPlan {
            pages: self.pages.resolve(page_count)?,
            copies: self.copies,
        })
    }
}

/// Resolved selection of one print job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintPlan {
    /// 1-based pages in selection order, deduplicated.
    pub pages: Vec<u32>,
    /// Requested copies.
    pub copies: u32,
}

/// A print-ready PDF plus the pages it contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPrint {
    /// Serialised PDF bytes.
    pub bytes: Vec<u8>,
    /// Pages in the prepared document.
    pub page_count: u32,
    /// Source pages selected, in order.
    pub source_pages: Vec<u32>,
}

/// Build the exact PDF for one ticket: selected pages only, rotated to the
/// requested orientation when needed.
///
/// The source document is not modified. Outlines are rebuilt for the
/// surviving pages by the engine; no tags or structure are invented.
///
/// # Errors
/// Usage error for an invalid ticket or page range; engine errors while
/// extracting or rotating.
pub fn prepare_pdf(document: &mut Document, ticket: &PrintTicket) -> Result<PreparedPrint> {
    let plan = ticket.plan(document.page_count())?;
    let (mut subset, _summary) = document.extract_to_document(&plan.pages)?;
    if ticket.orientation() != PrintOrientation::Auto {
        let want_landscape = ticket.orientation() == PrintOrientation::Landscape;
        let page_count = subset.page_count();
        for page in 1..=page_count {
            let info = subset.page_info(page)?;
            let is_landscape = info.width_points > info.height_points;
            if is_landscape != want_landscape {
                subset.rotate_page(page, 90)?;
            }
        }
    }
    let page_count = subset.page_count();
    Ok(PreparedPrint {
        bytes: subset.to_bytes()?,
        page_count,
        source_pages: plan.pages,
    })
}

/// Write a prepared job to `path` for the OS print path.
///
/// # Errors
/// I/O error when the temporary job file cannot be written.
pub fn write_print_file(path: &Path, prepared: &PreparedPrint) -> Result<()> {
    std::fs::write(path, &prepared.bytes).map_err(MpdfuError::Io)
}

#[cfg(test)]
mod tests {
    use super::{PageRange, PrintOrientation, PrintPaper, PrintTicket, prepare_pdf};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn ranges_parse_expand_and_display() -> TestResult<()> {
        let range = PageRange::parse("1-3,5,7-")?;
        assert_eq!(range.display(), "1-3,5,7-");
        assert_eq!(range.resolve(10)?, vec![1, 2, 3, 5, 7, 8, 9, 10]);
        assert_eq!(PageRange::parse("")?.resolve(3)?, vec![1, 2, 3]);
        assert_eq!(PageRange::parse(" 4 ").map(|r| r.display())?, "4");
        assert_eq!(
            PageRange::parse("2,2,1-2").map(|r| r.resolve(3))??,
            vec![2, 1]
        );
        Ok(())
    }

    #[test]
    fn invalid_ranges_are_usage_errors() -> TestResult<()> {
        for bad in ["0", "3-1", "x", "1,,2", "-", "1-"] {
            let parsed = PageRange::parse(bad);
            if bad == "1-" {
                assert!(parsed.is_ok(), "open range is valid");
            } else {
                assert!(parsed.is_err(), "{bad} must be rejected");
            }
        }
        let range = PageRange::parse("5")?;
        assert!(range.resolve(3).is_err());
        assert!(PageRange::all().resolve(0).is_err());
        Ok(())
    }

    #[test]
    fn ticket_clamps_and_validates() {
        let mut ticket = PrintTicket::default();
        assert_eq!(ticket.copies(), 1);
        ticket.set_copies(0);
        assert_eq!(ticket.copies(), 1);
        ticket.set_copies(5000);
        assert_eq!(ticket.copies(), 999);
        assert!(ticket.validate().is_ok());
        assert_eq!(ticket.orientation(), PrintOrientation::Auto);
        assert_eq!(ticket.paper(), PrintPaper::Auto);
        assert_eq!(PrintOrientation::all().len(), 3);
        assert_eq!(PrintPaper::all().len(), 7);
        assert_eq!(PrintPaper::A4.lp_name(), Some("A4"));
        assert_eq!(PrintPaper::Auto.lp_name(), None);
    }

    #[test]
    fn prepare_pdf_selects_pages_and_applies_orientation() -> TestResult<()> {
        let mut doc = crate::test_support::outline_document()?;
        let ticket = PrintTicket::default()
            .with_pages(PageRange::parse("2")?)
            .with_orientation(PrintOrientation::Landscape)
            .with_copies(2);
        let prepared = prepare_pdf(&mut doc, &ticket)?;
        assert_eq!(prepared.page_count, 1);
        assert_eq!(prepared.source_pages, vec![2]);
        let subset = mpdfu_engine::Document::open_from_bytes(&prepared.bytes, None)?;
        assert_eq!(subset.page_count(), 1);
        let info = subset.page_info(1)?;
        assert!(
            info.width_points > info.height_points,
            "landscape requested: {}x{}",
            info.width_points,
            info.height_points
        );
        // The source is unchanged.
        assert_eq!(doc.page_count(), 2);
        Ok(())
    }

    #[test]
    fn prepare_pdf_keeps_portrait_when_requested() -> TestResult<()> {
        let mut doc = crate::test_support::text_document(&["one"])?;
        let ticket = PrintTicket::default().with_orientation(PrintOrientation::Portrait);
        let prepared = prepare_pdf(&mut doc, &ticket)?;
        let subset = mpdfu_engine::Document::open_from_bytes(&prepared.bytes, None)?;
        let info = subset.page_info(1)?;
        assert!(info.height_points > info.width_points);
        Ok(())
    }

    #[test]
    fn write_print_file_writes_the_job() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut doc = crate::test_support::text_document(&["one"])?;
        let prepared = prepare_pdf(&mut doc, &PrintTicket::default())?;
        let path = dir.path().join("job.pdf");
        super::write_print_file(&path, &prepared)?;
        assert_eq!(std::fs::read(&path)?, prepared.bytes);
        Ok(())
    }

    #[test]
    fn plan_rejects_out_of_range_pages() -> TestResult<()> {
        let ticket = PrintTicket::default().with_pages(PageRange::parse("4")?);
        assert!(ticket.plan(2).is_err());
        Ok(())
    }
}
