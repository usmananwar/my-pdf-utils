use std::fmt;
use std::path::PathBuf;

use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

/// Supported PDF conversion output formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConvertFormat {
    /// Microsoft Word OOXML document.
    Docx,
    /// Microsoft Excel OOXML workbook.
    Xlsx,
    /// Microsoft `PowerPoint` OOXML presentation.
    Pptx,
    /// Self-contained HTML document.
    Html,
    /// Rich Text Format document.
    Rtf,
    /// UTF-8 plain text.
    Txt,
    /// PNG page image(s).
    Png,
    /// JPEG page image(s).
    Jpeg,
    /// TIFF page image(s).
    Tiff,
    /// PDF/A archival PDF.
    Pdfa,
}

impl ConvertFormat {
    /// Stable CLI/config name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Txt => "txt",
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Tiff => "tiff",
            Self::Pdfa => "pdfa",
        }
    }

    /// Default output file extension.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Txt => "txt",
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Tiff => "tiff",
            Self::Pdfa => "pdf",
        }
    }

    /// Whether this format is a text/document target.
    #[must_use]
    pub const fn is_text_target(self) -> bool {
        matches!(
            self,
            Self::Docx | Self::Xlsx | Self::Pptx | Self::Html | Self::Rtf | Self::Txt
        )
    }

    /// Whether this format renders pages as images.
    #[must_use]
    pub const fn is_image_target(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg | Self::Tiff)
    }

    /// Parse a user-facing format name.
    ///
    /// # Errors
    /// Usage error when the name is not a supported target.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "docx" => Ok(Self::Docx),
            "xlsx" => Ok(Self::Xlsx),
            "pptx" => Ok(Self::Pptx),
            "html" | "htm" => Ok(Self::Html),
            "rtf" => Ok(Self::Rtf),
            "txt" | "text" => Ok(Self::Txt),
            "png" => Ok(Self::Png),
            "jpg" | "jpeg" => Ok(Self::Jpeg),
            "tif" | "tiff" => Ok(Self::Tiff),
            "pdfa" | "pdf/a" | "pdf-a" => Ok(Self::Pdfa),
            other => Err(MpdfuError::usage(format!(
                "unsupported convert target '{other}': use docx, xlsx, pptx, html, rtf, txt, png, jpg, tiff, or pdfa"
            ))),
        }
    }
}

impl fmt::Display for ConvertFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// PDF/A conformance profile selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PdfaProfile {
    /// PDF/A-2b (default).
    #[default]
    A2b,
    /// PDF/A-1b.
    A1b,
    /// PDF/A-3b.
    A3b,
}

impl PdfaProfile {
    /// Stable CLI profile name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A2b => "pdfa-2b",
            Self::A1b => "pdfa-1b",
            Self::A3b => "pdfa-3b",
        }
    }

    /// Parse a user-facing PDF/A profile name.
    ///
    /// # Errors
    /// Usage error when the profile is not one of 2b, 1b or 3b.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "2b" | "pdfa-2b" | "pdf/a-2b" => Ok(Self::A2b),
            "1b" | "pdfa-1b" | "pdf/a-1b" => Ok(Self::A1b),
            "3b" | "pdfa-3b" | "pdf/a-3b" => Ok(Self::A3b),
            other => Err(MpdfuError::usage(format!(
                "unsupported PDF/A profile '{other}': use pdfa-2b, pdfa-1b, or pdfa-3b"
            ))),
        }
    }
}

/// Page selection for conversion.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PageSelection {
    /// Convert every page.
    #[default]
    All,
    /// Explicit page-range spec (1-based, e.g. `1-3,5,last`).
    Ranges(String),
}

impl PageSelection {
    /// Parse a page selection string.
    ///
    /// # Errors
    /// Usage error when the range syntax is invalid.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        // Validate syntax and token shape here; bounds are checked later
        // against the real page count in `resolve`.
        validate_page_range_spec(trimmed)?;
        Ok(Self::Ranges(trimmed.to_owned()))
    }

    /// Resolve selection to concrete 1-based page numbers.
    ///
    /// # Errors
    /// Usage error when a range lies outside the document.
    pub fn resolve(&self, page_count: u32) -> Result<Vec<u32>> {
        match self {
            Self::All => Ok((1..=page_count).collect()),
            Self::Ranges(spec) => parse_page_ranges(spec, page_count),
        }
    }

    /// Stable display form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::All => "all",
            Self::Ranges(spec) => spec,
        }
    }
}

/// Parse and resolve a page-range spec against `page_count`.
///
/// # Errors
/// Usage error for an empty document, invalid token or out-of-range page.
pub fn parse_page_ranges(spec: &str, page_count: u32) -> Result<Vec<u32>> {
    parse_page_ranges_inner(spec, page_count, true)
}

/// Check range syntax without materialising every selected page.
fn validate_page_range_spec(spec: &str) -> Result<()> {
    parse_page_ranges_inner(spec, u32::MAX, false).map(|_| ())
}

fn parse_page_ranges_inner(spec: &str, page_count: u32, expand: bool) -> Result<Vec<u32>> {
    if page_count == 0 {
        return Err(MpdfuError::usage("the document has no pages to convert"));
    }
    let mut out = Vec::new();
    for part in spec.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        let (start_raw, end_raw) = if let Some((a, b)) = token.split_once('-') {
            (a.trim(), b.trim())
        } else {
            (token, token)
        };
        let start = parse_page_token(start_raw, page_count)?;
        let end = if end_raw.is_empty() {
            page_count
        } else {
            parse_page_token(end_raw, page_count)?
        };
        if start == 0 || end == 0 || start > page_count || end > page_count {
            return Err(MpdfuError::usage(format!(
                "page range '{token}' is outside 1..={page_count}"
            )));
        }
        if !expand {
            out.push(start);
            continue;
        }
        if start <= end {
            for p in start..=end {
                out.push(p);
            }
        } else {
            let mut p = start;
            loop {
                out.push(p);
                if p == end {
                    break;
                }
                p -= 1;
            }
        }
    }
    if out.is_empty() {
        return Err(MpdfuError::usage("page range selected no pages"));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Parse a single page token (`N`, `last`, `last-N`).
fn parse_page_token(token: &str, page_count: u32) -> Result<u32> {
    let lower = token.to_ascii_lowercase();
    if lower == "last" {
        return Ok(page_count);
    }
    if let Some(n) = lower.strip_prefix("last-") {
        let offset: u32 = n
            .trim()
            .parse()
            .map_err(|_| MpdfuError::usage(format!("invalid page token '{token}'")))?;
        return Ok(page_count.saturating_sub(offset).max(1));
    }
    token
        .parse::<u32>()
        .map_err(|_| MpdfuError::usage(format!("invalid page token '{token}'")))
}

/// Options for one conversion run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertOptions {
    /// Target output format.
    pub format: ConvertFormat,
    /// Page selection.
    pub pages: PageSelection,
    /// PDF/A profile (used when format is pdfa).
    pub pdfa_profile: PdfaProfile,
    /// Render DPI for image/PDF-A output.
    pub dpi: u32,
    /// JPEG quality (1-100).
    pub jpeg_quality: u8,
    /// Whether OCR should be used for scanned/image-only inputs.
    pub ocr: bool,
    /// OCR language code(s).
    pub ocr_lang: String,
    /// Optional explicit local OCR helper path.
    pub ocr_helper: Option<PathBuf>,
    /// Optional explicit tessdata directory.
    pub ocr_tessdata: Option<PathBuf>,
    /// DPI used for OCR preprocessing.
    pub ocr_dpi: u32,
}

impl ConvertOptions {
    /// Defaults for the given target format.
    #[must_use]
    pub fn new(format: ConvertFormat) -> Self {
        Self {
            format,
            pages: PageSelection::All,
            pdfa_profile: PdfaProfile::A2b,
            dpi: 200,
            jpeg_quality: 85,
            ocr: false,
            ocr_lang: "eng".to_owned(),
            ocr_helper: None,
            ocr_tessdata: None,
            ocr_dpi: 300,
        }
    }

    /// Validate option values.
    ///
    /// # Errors
    /// Usage error when a DPI, quality or OCR setting is out of range.
    pub fn validate(&self) -> Result<()> {
        if !(72..=600).contains(&self.dpi) {
            return Err(MpdfuError::usage("--dpi must be between 72 and 600"));
        }
        if self.jpeg_quality == 0 || self.jpeg_quality > 100 {
            return Err(MpdfuError::usage(
                "--jpeg-quality must be between 1 and 100",
            ));
        }
        if self.ocr && self.ocr_lang.trim().is_empty() {
            return Err(MpdfuError::usage("--ocr-lang must not be empty"));
        }
        if !(72..=600).contains(&self.ocr_dpi) {
            return Err(MpdfuError::usage("--ocr-dpi must be between 72 and 600"));
        }
        Ok(())
    }
}

/// One conversion task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertTask {
    /// Source PDF path.
    pub input: PathBuf,
    /// Explicit output path/base; `None` derives a default.
    pub output: Option<PathBuf>,
    /// Conversion options.
    pub options: ConvertOptions,
}

impl ConvertTask {
    /// Create a task for an input and options.
    #[must_use]
    pub fn new(input: impl Into<PathBuf>, options: ConvertOptions) -> Self {
        Self {
            input: input.into(),
            output: None,
            options,
        }
    }
}
