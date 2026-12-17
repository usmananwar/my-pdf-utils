//! Option model and the shared 1-based page-range syntax for OCR.
//!
//! The CLI handler and the GUI form both build an [`OcrOptions`] value, then
//! call the same controller. That is the CLI/GUI equivalence seam: identical
//! options always produce the same searchable-PDF structure.

use std::path::PathBuf;

use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

/// Orientation and deskew mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OrientationMode {
    /// Detect and correct skew/orientation only when the measurement is
    /// significant (the default).
    #[default]
    Auto,
    /// Always run the detection and correction pass.
    On,
    /// Leave every page's geometry untouched.
    Off,
}

impl OrientationMode {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Parse a selector value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "yes" => Some(Self::Auto),
            "on" | "true" => Some(Self::On),
            "off" | "no" | "false" => Some(Self::Off),
            _ => None,
        }
    }

    /// Whether any preprocessing is allowed for this mode.
    #[must_use]
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// One inclusive span of 1-based pages; `None` means "through last".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageSpan {
    start: u32,
    end: Option<u32>,
}

/// A parsed set of 1-based page numbers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageSelection {
    spans: Vec<PageSpan>,
    all: bool,
}

impl PageSelection {
    /// Select every page.
    #[must_use]
    pub fn all() -> Self {
        Self {
            spans: Vec::new(),
            all: true,
        }
    }

    /// Select an explicit, sorted list of pages.
    #[must_use]
    pub fn pages(numbers: Vec<u32>) -> Self {
        let spans = numbers
            .into_iter()
            .map(|start| PageSpan {
                start,
                end: Some(start),
            })
            .collect();
        Self { spans, all: false }
    }

    /// Whether every page is selected.
    #[must_use]
    pub const fn is_all(&self) -> bool {
        self.all
    }

    /// Whether `page` is selected out of `page_count` pages.
    #[must_use]
    pub fn contains(&self, page: u32, page_count: u32) -> bool {
        if self.all {
            return page >= 1 && page <= page_count;
        }
        self.spans.iter().any(|span| {
            let start = if span.start == u32::MAX {
                page_count
            } else {
                span.start
            };
            let end = match span.end {
                None | Some(u32::MAX) => page_count,
                Some(value) => value.min(page_count),
            };
            page >= start && page <= end && page <= page_count
        })
    }

    /// Expanded 1-based page numbers for a document of `page_count` pages.
    #[must_use]
    pub fn resolve(&self, page_count: u32) -> Vec<u32> {
        if self.all {
            return (1..=page_count).collect();
        }
        let mut out = Vec::new();
        for span in &self.spans {
            let start = if span.start == u32::MAX {
                page_count
            } else {
                span.start
            };
            let end = match span.end {
                None | Some(u32::MAX) => page_count,
                Some(value) => value.min(page_count),
            };
            for page in start..=end {
                if !out.contains(&page) {
                    out.push(page);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// Canonical text form (empty means the default `all`).
    #[must_use]
    pub fn as_text(&self) -> String {
        if self.all {
            return String::new();
        }
        self.spans
            .iter()
            .map(|span| match span.end {
                None => format!("{}-", span.start),
                Some(u32::MAX) => "last".to_owned(),
                Some(end) if end == span.start => span.start.to_string(),
                Some(end) => format!("{}-{}", span.start, end),
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Parse the shared page-range syntax (`all`, `1-3,5,8-10,last`, `4-`,
/// `4-last`). `last` is stored internally as [`u32::MAX`] and resolved against
/// the document's page count.
///
/// # Errors
/// Usage error for empty, malformed, out-of-order, or zero-based ranges.
pub fn parse_page_range(text: &str) -> Result<PageSelection> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok(PageSelection::all());
    }
    let mut spans = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(MpdfuError::usage("page range contains an empty item"));
        }
        let (start_text, end_text) = match part.split_once('-') {
            Some((start, end)) => (start.trim(), Some(end.trim())),
            None => (part, None),
        };
        let start = parse_page_token(start_text)?;
        let span = match end_text {
            None => PageSpan {
                start,
                end: Some(start),
            },
            Some("" | "last") => PageSpan { start, end: None },
            Some(end) => {
                let end = parse_page_token(end)?;
                if end < start {
                    return Err(MpdfuError::usage(format!(
                        "page range '{part}' ends before it starts"
                    )));
                }
                PageSpan {
                    start,
                    end: Some(end),
                }
            }
        };
        spans.push(span);
    }
    if spans.is_empty() {
        return Err(MpdfuError::usage("page range selected no pages"));
    }
    Ok(PageSelection { spans, all: false })
}

fn parse_page_token(token: &str) -> Result<u32> {
    if token.eq_ignore_ascii_case("last") {
        return Ok(u32::MAX);
    }
    let value = token
        .parse::<u32>()
        .map_err(|_| MpdfuError::usage(format!("invalid page number '{token}'")))?;
    if value == 0 {
        return Err(MpdfuError::usage("page numbers are 1-based"));
    }
    Ok(value)
}

/// All options that affect the produced document.
///
/// Paths for the helper, language data and config are explicit so tests and
/// offline installs can redirect them without touching process-global state.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrOptions {
    /// 1-based page selection; an empty selection means all pages.
    pub pages: PageSelection,
    /// Language codes passed to the helper (`eng` by default).
    pub languages: Vec<String>,
    /// Rasterisation DPI for PDF pages.
    pub dpi: u32,
    /// Orientation/deskew mode.
    pub orientation: OrientationMode,
    /// Explicit local helper executable path.
    pub helper: Option<PathBuf>,
    /// Expected SHA-256 of the helper (hex), when known.
    pub helper_sha256: Option<String>,
    /// Explicit tessdata directory (contains `*.traineddata`).
    pub tessdata: Option<PathBuf>,
    /// Override for the per-user config directory (language-pack store).
    pub config_dir: Option<PathBuf>,
    /// Explicit output path (`None` uses the runtime `-ocr` naming policy).
    pub out: Option<PathBuf>,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            pages: PageSelection::all(),
            languages: vec!["eng".to_owned()],
            dpi: 300,
            orientation: OrientationMode::Auto,
            helper: None,
            helper_sha256: None,
            tessdata: None,
            config_dir: None,
            out: None,
        }
    }
}

impl OcrOptions {
    /// Validate cross-field constraints.
    ///
    /// # Errors
    /// Usage error for an unsupported DPI, no language, or an invalid code.
    pub fn validate(&self) -> Result<()> {
        if !(72..=600).contains(&self.dpi) {
            return Err(MpdfuError::usage("OCR DPI must be between 72 and 600"));
        }
        if self.languages.is_empty() {
            return Err(MpdfuError::usage("at least one language is required"));
        }
        for code in &self.languages {
            if code.is_empty()
                || code.len() > 32
                || !code
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
            {
                return Err(MpdfuError::usage(format!(
                    "invalid OCR language code '{code}'"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{OrientationMode, parse_page_range};

    #[test]
    fn page_ranges_cover_the_documented_syntax() {
        let all = parse_page_range("all").unwrap_or_default();
        assert!(all.is_all());
        let range = parse_page_range("1-3,5,last").unwrap_or_default();
        assert_eq!(range.resolve(9), vec![1, 2, 3, 5, 9]);
        let open = parse_page_range("4-").unwrap_or_default();
        assert_eq!(open.resolve(9), (4..=9).collect::<Vec<_>>());
        assert!(parse_page_range("0").is_err());
        assert!(parse_page_range("5-2").is_err());
        assert!(parse_page_range("x").is_err());
    }

    #[test]
    fn orientation_modes_roundtrip() {
        for (text, expected) in [
            ("auto", OrientationMode::Auto),
            ("on", OrientationMode::On),
            ("off", OrientationMode::Off),
        ] {
            let parsed = OrientationMode::parse(text);
            assert_eq!(parsed, Some(expected));
            if let Some(parsed) = parsed {
                assert_eq!(parsed.as_str(), text);
            }
        }
        assert!(OrientationMode::parse("sideways").is_none());
    }
}
