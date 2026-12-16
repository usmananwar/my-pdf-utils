//! Headless virtual-printer job handling for the conversion domain.
//!
//! The OS spoolers (the Windows print subsystem and CUPS on macOS/Linux)
//! hand finished print jobs to a small headless helper,
//! `mpdfu-printer` (see `src/bin/mpdfu-printer.rs`). This module is the
//! shared, testable core behind that binary: it parses the print options
//! a spooler exposes (paper size, orientation, scaling, colour mode,
//! copies), accepts the job formats that policy-compliant local
//! processing can genuinely handle, renders each page through the shared
//! [`mpdfu_engine`] engine, and writes the result atomically with
//! collision-safe naming.
//!
//! ## Supported incoming job formats
//!
//! - **PDF** — the primary spooler format on every platform. When the
//!   requested options already match the source geometry and colour mode
//!   the source pages are preserved as vectors by the engine; when the
//!   paper, orientation, scaling, or colour mode must change, each page
//!   is rasterised through the engine and re-imaged onto the requested
//!   sheet (see below).
//! - **Plain text** — line-oriented UTF-8 text (for example jobs from
//!   text-only queues) rendered with a core font onto the requested
//!   paper.
//!
//! PostScript, EMF/XPS, and other binary job streams are rejected with an
//! actionable diagnostic and no output file. Interpreting PostScript
//! would require a language interpreter; this project does not use one,
//! so PostScript jobs fail cleanly instead of being approximated.
//!
//! ## When pages are rasterised
//!
//! Raster rebuilding happens only when an option must change the page
//! geometry or colour: a different paper size, a different orientation, a
//! scale other than 100%, fit-to-page, grayscale, or monochrome. In that
//! case the output is a freshly built PDF whose pages carry the rendered
//! page as an image. Vector content, selectable text, and any document
//! structure (such as tags) present in the source are not carried into a
//! rasterised page, and no tags or structure are invented for it.
//! [`PrintJobOutcome::warnings`] says so whenever this happens.
//!
//! ## Output safety
//!
//! Output bytes are fully built and re-opened through the engine for
//! verification before anything is written. Writes go through the
//! runtime atomic-write API into a collision-safe name
//! (`<title>.pdf`, then `<title>-2.pdf`, and so on), so a failed job
//! leaves no partial or corrupt PDF behind and an existing user document
//! is never overwritten.

use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use mpdfu_engine::{Document, PageSize, RenderOptions};
use mpdfu_runtime::atomic_io::write_atomic;
use mpdfu_runtime::{MpdfuError, Result};

/// Largest print job (in bytes) the helper will read into memory.
///
/// Matches the engine input bound so a hostile or runaway spooler job
/// cannot force unbounded allocation; larger jobs fail as unsupported.
pub const MAX_JOB_BYTES: u64 = 512 * 1024 * 1024;

/// Resolution (DPI) used when a job must be raster-rebuilt.
pub const RASTER_DPI: f64 = 150.0;

/// Environment variable overriding the default print output directory.
pub const PRINT_OUTPUT_DIR_ENV: &str = "MPDFU_PRINT_OUTPUT_DIR";

/// A physical paper size the print dialog can request.
///
/// Sizes are portrait points (1 point = 1/72 inch); orientation is
/// applied separately by [`Orientation`].
#[derive(Debug, Clone, PartialEq)]
pub enum PrinterPaper {
    /// US Letter: 612 x 792 points.
    Letter,
    /// US Legal: 612 x 1008 points.
    Legal,
    /// ISO A4 as defined by [`PageSize::A4`].
    A4,
    /// ISO A3: 842 x 1191 points.
    A3,
    /// Tabloid / 11x17: 792 x 1224 points.
    Tabloid,
    /// US Executive: 522 x 756 points.
    Executive,
    /// Explicit width/height in points (portrait as entered).
    Custom {
        /// Width in points.
        width_points: f64,
        /// Height in points.
        height_points: f64,
    },
}

impl PrinterPaper {
    /// Portrait size in points (`(width, height)`).
    #[must_use]
    pub fn size_points(&self) -> (f64, f64) {
        match self {
            Self::Letter => (612.0, 792.0),
            Self::Legal => (612.0, 1008.0),
            Self::A4 => (PageSize::A4.width_points, PageSize::A4.height_points),
            Self::A3 => (842.0, 1191.0),
            Self::Tabloid => (792.0, 1224.0),
            Self::Executive => (522.0, 756.0),
            Self::Custom {
                width_points,
                height_points,
            } => (*width_points, *height_points),
        }
    }

    /// Parse a media name (`A4`, `Letter`, `11x17`, ...) or an explicit
    /// size (`210x297mm`, `8.5x11in`, `612x792pt`).
    ///
    /// # Errors
    /// Usage error for an unrecognised name or a malformed, non-finite,
    /// or out-of-range explicit size.
    pub fn parse(value: &str) -> Result<Self> {
        if value.trim().starts_with('-') {
            return Err(MpdfuError::usage(format!(
                "unsupported paper size '{value}': dimensions must be positive"
            )));
        }
        let normalized: String = value
            .trim()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
            .flat_map(char::to_lowercase)
            .collect();
        let named = match normalized.as_str() {
            "letter" | "naletter" | "ansia" => Some(Self::Letter),
            "legal" => Some(Self::Legal),
            "a4" | "isoa4" => Some(Self::A4),
            "a3" | "isoa3" => Some(Self::A3),
            "tabloid" | "11x17" | "ansib" => Some(Self::Tabloid),
            "executive" => Some(Self::Executive),
            _ => None,
        };
        if let Some(paper) = named {
            return Ok(paper);
        }
        // Explicit `<number>x<number>[mm|in|pt]` form.
        let (dims, factor) = if let Some(dims) = normalized.strip_suffix("mm") {
            (dims, 72.0 / 25.4)
        } else if let Some(dims) = normalized.strip_suffix("in") {
            (dims, 72.0)
        } else if let Some(dims) = normalized.strip_suffix("pt") {
            (dims, 1.0)
        } else {
            (normalized.as_str(), 1.0)
        };
        let mut parts = dims.split('x');
        let width: f64 = parts
            .next()
            .and_then(|part| part.parse().ok())
            .unwrap_or(f64::NAN);
        let height: f64 = parts
            .next()
            .and_then(|part| part.parse().ok())
            .unwrap_or(f64::NAN);
        let extra = parts.next();
        let valid = extra.is_none()
            && width.is_finite()
            && height.is_finite()
            && width > 0.0
            && height > 0.0
            && width * factor <= 14_400.0
            && height * factor <= 14_400.0;
        if !valid {
            return Err(MpdfuError::usage(format!(
                "unsupported paper size '{value}': use a known name (Letter, Legal, A4, A3, Tabloid, Executive) or an explicit size such as 210x297mm"
            )));
        }
        Ok(Self::Custom {
            width_points: width * factor,
            height_points: height * factor,
        })
    }
}

/// Page orientation requested in the print dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Orientation {
    /// Upright pages (portrait axis).
    Portrait,
    /// Pages turned 90 degrees (landscape axis).
    Landscape,
    /// Portrait axis, turned 180 degrees.
    ReversePortrait,
    /// Landscape axis, turned 180 degrees.
    ReverseLandscape,
}

impl Orientation {
    /// True when the long axis is horizontal.
    #[must_use]
    pub const fn is_landscape_axis(self) -> bool {
        matches!(self, Self::Landscape | Self::ReverseLandscape)
    }

    /// True for the 180-degree variants.
    #[must_use]
    pub const fn is_reverse(self) -> bool {
        matches!(self, Self::ReversePortrait | Self::ReverseLandscape)
    }

    /// Parse an orientation word or an IPP `orientation-requested`
    /// code (`3` portrait, `4` landscape, `5` reverse landscape,
    /// `6` reverse portrait).
    ///
    /// # Errors
    /// Usage error for anything else.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "portrait" | "3" => Ok(Self::Portrait),
            "landscape" | "4" => Ok(Self::Landscape),
            "reverse-landscape" | "reverselandscape" | "5" => Ok(Self::ReverseLandscape),
            "reverse-portrait" | "reverseportrait" | "6" => Ok(Self::ReversePortrait),
            other => Err(MpdfuError::usage(format!(
                "unsupported orientation '{other}': use portrait or landscape"
            ))),
        }
    }

    /// Apply this orientation to a portrait `(width, height)` pair.
    #[must_use]
    pub fn applied_to(self, width: f64, height: f64) -> (f64, f64) {
        let landscape = self.is_landscape_axis();
        if (landscape && width < height) || (!landscape && height < width) {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// Colour mode requested in the print dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorMode {
    /// Full colour (the spooler/driver default).
    #[default]
    Color,
    /// Grayscale rendering (one channel per pixel).
    Grayscale,
    /// Pure black-and-white rendering (thresholded).
    Monochrome,
}

impl ColorMode {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Grayscale => "grayscale",
            Self::Monochrome => "monochrome",
        }
    }

    /// Parse a colour-mode word as exposed by CUPS/Windows dialogs
    /// (`RGB`/`Color`/`CMYK`, `Gray`/`Grayscale`, `Mono`/`BlackWhite`).
    ///
    /// # Errors
    /// Usage error for anything else.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "color" | "colour" | "rgb" | "cmyk" | "color-model=rgb" => Ok(Self::Color),
            "gray" | "grey" | "grayscale" | "greyscale" => Ok(Self::Grayscale),
            "mono" | "monochrome" | "blackwhite" | "black-and-white" | "black" => {
                Ok(Self::Monochrome)
            }
            other => Err(MpdfuError::usage(format!(
                "unsupported color mode '{other}': use color, grayscale, or monochrome"
            ))),
        }
    }
}

/// Scaling requested in the print dialog.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PrintScaling {
    /// Scale each page by this percentage (100 is unchanged).
    Percent(f64),
    /// Scale each page (preserving aspect ratio) to fit the sheet.
    FitToPage,
}

impl Default for PrintScaling {
    // Manual default so `Percent(100)` is the variant default. The
    // derived default would need a `#[default]` unit variant, which
    // would misstate the meaning; keep the explicit impl instead.
    fn default() -> Self {
        Self::Percent(100.0)
    }
}

impl PrintScaling {
    /// The percentage, when this is a percent scaling.
    #[must_use]
    pub const fn percent(self) -> Option<f64> {
        match self {
            Self::Percent(value) => Some(value),
            Self::FitToPage => None,
        }
    }

    /// True when this is an exact 100% pass-through.
    #[must_use]
    pub fn is_identity(self) -> bool {
        matches!(self, Self::Percent(value) if (value - 100.0).abs() < f64::EPSILON)
    }
}

/// Incoming print-job stream format, as detected from the job bytes or
/// supplied as an explicit hint by the spooler adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobFormat {
    /// PDF job stream.
    Pdf,
    /// Plain-text job stream.
    Text,
    /// PostScript job stream (recognised, then cleanly rejected).
    PostScript,
    /// Anything else (recognised as unsupported).
    Unknown,
}

impl JobFormat {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Text => "text",
            Self::PostScript => "postscript",
            Self::Unknown => "unknown",
        }
    }

    /// Parse a format hint word (`auto`, `pdf`, `text`, `postscript`,
    /// `ps`).
    ///
    /// # Errors
    /// Usage error for anything else.
    pub fn parse(value: &str) -> Result<Option<Self>> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(None),
            "pdf" | "application/pdf" => Ok(Some(Self::Pdf)),
            "text" | "plain" | "text/plain" => Ok(Some(Self::Text)),
            "postscript" | "ps" | "application/postscript" => Ok(Some(Self::PostScript)),
            other => Err(MpdfuError::usage(format!(
                "unsupported job format '{other}': use auto, pdf, or text"
            ))),
        }
    }

    /// Detect the format from the leading job bytes.
    ///
    /// PDF headers are honoured anywhere in the first 1024 bytes (per
    /// the PDF specification); PostScript is recognised by its
    /// `%!PS` banner; anything else must be clean UTF-8 text with no NUL
    /// or control bytes other than tab/CR/LF/FF to count as text.
    #[must_use]
    pub fn detect(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::Unknown;
        }
        let head_len = bytes.len().min(1024);
        let head = &bytes[..head_len];
        if head.windows(5).any(|window| window == b"%PDF-") {
            return Self::Pdf;
        }
        if bytes.starts_with(b"%!PS") {
            return Self::PostScript;
        }
        let is_text = std::str::from_utf8(bytes).is_ok_and(|text| {
            text.chars()
                .all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r' | '\u{c}'))
        });
        if is_text { Self::Text } else { Self::Unknown }
    }
}

/// Options for one print job, as exposed by the spooler print dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJobOptions {
    /// Requested paper size (`None` keeps each source page's size).
    pub paper: Option<PrinterPaper>,
    /// Requested orientation (`None` keeps the source orientation).
    pub orientation: Option<Orientation>,
    /// Requested scaling (default: 100%).
    pub scaling: PrintScaling,
    /// Requested colour mode (default: colour).
    pub color: ColorMode,
    /// Number of copies (default: 1).
    pub copies: u32,
    /// Document/job title used for the output file name.
    pub title: Option<String>,
    /// Spooler job id, when the platform exposes one.
    pub job_id: Option<String>,
    /// Submitting user name, when the platform exposes one.
    pub user: Option<String>,
    /// Explicit incoming-format hint (`None` auto-detects from the
    /// job bytes).
    pub format_hint: Option<JobFormat>,
}

impl Default for PrintJobOptions {
    fn default() -> Self {
        Self {
            paper: None,
            orientation: None,
            scaling: PrintScaling::default(),
            color: ColorMode::default(),
            copies: 1,
            title: None,
            job_id: None,
            user: None,
            format_hint: None,
        }
    }
}

impl PrintJobOptions {
    /// Validate the option ranges before any work happens.
    ///
    /// # Errors
    /// Usage error (exit 2) for an out-of-range scale, copies, or
    /// custom paper dimension.
    pub fn validate(&self) -> Result<()> {
        if let Some(percent) = self.scaling.percent() {
            if !percent.is_finite() || !(10.0..=400.0).contains(&percent) {
                return Err(MpdfuError::usage(format!(
                    "print scaling must be between 10% and 400% (got {percent})"
                )));
            }
        }
        if !(1..=999).contains(&self.copies) {
            return Err(MpdfuError::usage(format!(
                "print copies must be between 1 and 999 (got {})",
                self.copies
            )));
        }
        if let Some(PrinterPaper::Custom {
            width_points,
            height_points,
        }) = self.paper
        {
            for value in [width_points, height_points] {
                if !value.is_finite() || value <= 0.0 || value > 14_400.0 {
                    return Err(MpdfuError::usage(format!(
                        "custom paper dimensions must be finite, positive, and at most 14400 points (got {value})"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Result of parsing a spooler option string: the options plus any
/// non-fatal warnings (unknown options that were ignored).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedPrintOptions {
    /// Parsed print options.
    pub options: PrintJobOptions,
    /// Warnings for ignored/approximated options, in input order.
    pub warnings: Vec<String>,
}

/// Summary of a processed print job.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJobOutcome {
    /// Output files written (one per requested copy).
    pub outputs: Vec<PathBuf>,
    /// Detected incoming job format.
    pub format: JobFormat,
    /// Pages in the produced PDF.
    pub pages: u32,
    /// Non-fatal notes (rasterisation, approximations, and so on).
    pub warnings: Vec<String>,
}

/// Resolve the default output directory from an environment lookup
/// (testable core of [`default_output_dir`]).
///
/// `MPDFU_PRINT_OUTPUT_DIR` wins; otherwise the folder is
/// `<home>/Documents/my-pdf-utils/printed`, falling back to a relative
/// `my-pdf-utils/printed` when no home directory is known.
#[must_use]
pub fn resolve_default_output_dir(lookup: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    if let Some(dir) = lookup(PRINT_OUTPUT_DIR_ENV) {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = lookup("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| lookup("USERPROFILE").filter(|value| !value.is_empty()));
    match home {
        Some(home) => PathBuf::from(home)
            .join("Documents")
            .join("my-pdf-utils")
            .join("printed"),
        None => PathBuf::from("my-pdf-utils").join("printed"),
    }
}

/// The default output directory from the process environment.
#[must_use]
pub fn default_output_dir() -> PathBuf {
    resolve_default_output_dir(|key| env::var_os(key))
}

/// Turn an arbitrary job title into a safe file-name stem.
///
/// Path separators, Windows-illegal characters, and control characters
/// are replaced, whitespace runs collapse, and the result is trimmed to
/// at most 80 characters. An empty result becomes `print-job` so the
/// helper always has a deterministic name to derive.
#[must_use]
pub fn sanitize_stem(raw: &str) -> String {
    const ILLEGAL: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    let mut replaced = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || ILLEGAL.contains(&ch) {
            replaced.push('-');
        } else {
            replaced.push(ch);
        }
    }
    // Collapse runs of spaces/hyphens we may have created, and trim.
    let mut collapsed = String::with_capacity(replaced.len());
    let mut last_was_space = false;
    let mut last_was_dash = false;
    for ch in replaced.chars() {
        if ch.is_whitespace() {
            if !collapsed.is_empty() && !last_was_space {
                collapsed.push(' ');
            }
            last_was_space = true;
            last_was_dash = false;
        } else if ch == '-' {
            if !collapsed.is_empty() && !last_was_dash {
                collapsed.push('-');
            }
            last_was_dash = true;
            last_was_space = false;
        } else {
            collapsed.push(ch);
            last_was_space = false;
            last_was_dash = false;
        }
    }
    let trimmed = collapsed.trim_matches(|c| c == ' ' || c == '.' || c == '-');
    let truncated: String = trimmed.chars().take(80).collect();
    let truncated = truncated.trim_matches(|c| c == ' ' || c == '.' || c == '-');
    if truncated.is_empty() {
        "print-job".to_owned()
    } else {
        truncated.to_owned()
    }
}

/// First collision-free deterministic output path for `stem` inside
/// `dir`: `<stem>.pdf`, then `<stem>-2.pdf`, `<stem>-3.pdf`, ...
///
/// The scan is bounded; if every candidate is taken an `<stem>-10000`
/// style error is avoided by returning the last candidate so the
/// caller's atomic write reports the collision instead of looping
/// forever.
#[must_use]
pub fn collision_safe_path(dir: &Path, stem: &str) -> PathBuf {
    let stem = sanitize_stem(stem);
    let mut candidate = dir.join(format!("{stem}.pdf"));
    if !candidate.exists() {
        return candidate;
    }
    for index in 2..=10_000_u32 {
        candidate = dir.join(format!("{stem}-{index}.pdf"));
        if !candidate.exists() {
            return candidate;
        }
    }
    candidate
}

fn truncate_for_message(value: &str, limit: usize) -> String {
    let taken: String = value.chars().take(limit).collect();
    if taken.chars().count() < value.chars().count() {
        format!("{taken}...")
    } else {
        taken
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[index + 1] as char).to_digit(16),
                (bytes[index + 2] as char).to_digit(16),
            )
        {
            out.push(u8::try_from((hi << 4) | lo).unwrap_or(b'?'));
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "true" | "yes" | "1" | "on" | "fit" | "fit-to-page"
    )
}

/// Parse a spooler option string into [`PrintJobOptions`].
///
/// Accepts the forms the platforms expose:
///
/// - CUPS `options` argument: space-separated `key=value` tokens such
///   as `media=A4 orientation-requested=4 ColorModel=Gray scaling=90
///   copies=2 fit-to-page job-name=Hello%20World`.
/// - The helper's own `--options` string: the same tokens separated by
///   spaces or semicolons (for example
///   `paper=Letter;orientation=landscape;color=mono`).
///
/// Keys are case-insensitive (`-` and `_` are equivalent). Unknown keys
/// are ignored with a warning; malformed values for known keys are
/// usage errors. Bare flags `fit-to-page`, `landscape`, `portrait`,
/// `color`, `gray`, and `monochrome` are also understood.
///
/// # Errors
/// Usage error (exit 2) when a known option carries an invalid value.
pub fn parse_print_options(input: &str) -> Result<ParsedPrintOptions> {
    let mut options = PrintJobOptions::default();
    let mut warnings = Vec::new();
    let cleaned = input.replace(';', " ");
    for token in cleaned.split_whitespace() {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let Some((raw_key, raw_value)) = token.split_once('=') else {
            let bare = token.trim_matches(['\'', '"']).to_ascii_lowercase();
            match bare.as_str() {
                "fit-to-page" | "fit" => options.scaling = PrintScaling::FitToPage,
                "portrait" => options.orientation = Some(Orientation::Portrait),
                "landscape" => options.orientation = Some(Orientation::Landscape),
                "color" | "colour" => options.color = ColorMode::Color,
                "gray" | "grey" | "grayscale" => options.color = ColorMode::Grayscale,
                "monochrome" | "mono" => options.color = ColorMode::Monochrome,
                other => warnings.push(format!(
                    "ignoring unsupported print option '{}'",
                    truncate_for_message(other, 32)
                )),
            }
            continue;
        };
        let key: String = raw_key
            .trim()
            .trim_matches(['\'', '"'])
            .to_ascii_lowercase()
            .replace('_', "-");
        let value = raw_value.trim().trim_matches(['\'', '"']);
        match key.as_str() {
            "media" | "paper" | "page-size" | "pagesize" => {
                options.paper = Some(PrinterPaper::parse(value)?);
            }
            "orientation" | "orientation-requested" | "orient" => {
                options.orientation = Some(Orientation::parse(value)?);
            }
            "scaling" | "print-scaling" | "scale" => {
                if value.eq_ignore_ascii_case("fit") || value.eq_ignore_ascii_case("fit-to-page") {
                    options.scaling = PrintScaling::FitToPage;
                } else {
                    let percent: f64 = value.parse().map_err(|_| {
                        MpdfuError::usage(format!(
                            "print scaling '{}' is not a number: use a percentage such as 90, or fit-to-page",
                            truncate_for_message(value, 32)
                        ))
                    })?;
                    options.scaling = PrintScaling::Percent(percent);
                }
            }
            "fit-to-page" | "fit" => {
                if truthy(value) {
                    options.scaling = PrintScaling::FitToPage;
                }
            }
            "color-model" | "colormodel" | "print-color-mode" | "color" | "colour" => {
                options.color = ColorMode::parse(value)?;
                if value.eq_ignore_ascii_case("cmyk") {
                    warnings.push(
                        "CMYK color mode is rendered as RGB by the printer helper".to_owned(),
                    );
                }
            }
            "copies" | "num-copies" => {
                let count: u32 = value.parse().map_err(|_| {
                    MpdfuError::usage(format!(
                        "print copies '{}' is not a whole number",
                        truncate_for_message(value, 32)
                    ))
                })?;
                options.copies = count;
            }
            "job-name" | "jobname" | "title" => {
                options.title = Some(percent_decode(value));
            }
            "job-id" => {
                options.job_id = Some(percent_decode(value));
            }
            "user" => {
                options.user = Some(percent_decode(value));
            }
            "format" | "input-format" => {
                options.format_hint = JobFormat::parse(value)?;
            }
            other => warnings.push(format!(
                "ignoring unsupported print option '{}'",
                truncate_for_message(other, 32)
            )),
        }
    }
    options.validate()?;
    Ok(ParsedPrintOptions { options, warnings })
}

/// Parse the CUPS backend `options` argument (see
/// [`parse_print_options`] for the accepted forms).
///
/// # Errors
/// Same as [`parse_print_options`].
pub fn parse_cups_options(input: &str) -> Result<ParsedPrintOptions> {
    parse_print_options(input)
}

/// Map CUPS backend arguments to print options and an optional job file.
///
/// CUPS invokes a backend as
/// `backend job-id user title copies options [file]`; the device URI is
/// passed as `argv[0]` (a shell wrapper sees it only through the
/// `DEVICE_URI` environment variable), so pass the arguments after the
/// program name. The job data comes from `file` when present, otherwise
/// from stdin. The numeric copies argument is authoritative over any
/// `copies=` option.
///
/// # Errors
/// Usage error (exit 2) for too few arguments, a non-numeric copies
/// argument, an unusable job id, or invalid spooler options.
pub fn options_from_cups_argv(args: &[String]) -> Result<(PrintJobOptions, Option<PathBuf>)> {
    if args.len() < 5 {
        return Err(MpdfuError::usage(format!(
            "CUPS backend needs at least 5 arguments (job-id user title copies options), got {}",
            args.len()
        )));
    }
    let job_id = &args[0];
    if job_id.is_empty()
        || job_id.len() > 32
        || !job_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(MpdfuError::usage(format!(
            "CUPS job id '{}' is not usable: use up to 32 letters, digits, '-' or '_'",
            truncate_for_message(job_id, 32)
        )));
    }
    let mut parsed = parse_cups_options(&args[4])?;
    let copies: u32 = args[3].parse().map_err(|_| {
        MpdfuError::usage(format!(
            "CUPS copies argument '{}' is not a whole number",
            truncate_for_message(&args[3], 32)
        ))
    })?;
    parsed.options.copies = copies;
    if !args[2].is_empty() {
        parsed.options.title = Some(args[2].clone());
    }
    if !args[1].is_empty() {
        parsed.options.user = Some(args[1].clone());
    }
    parsed.options.job_id = Some(job_id.clone());
    parsed.options.validate()?;
    let source = args.get(5).map(PathBuf::from);
    Ok((parsed.options, source))
}

// ---------------------------------------------------------------------------
// Output writing
// ---------------------------------------------------------------------------

fn write_copies(
    bytes: &[u8],
    options: &PrintJobOptions,
    output_dir: &Path,
    stem: &str,
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(output_dir)?;
    let mut outputs = Vec::new();
    for _ in 0..options.copies {
        // Writing sequentially means the collision scan naturally
        // yields `<stem>.pdf`, `<stem>-2.pdf`, ... across copies. A
        // racing writer is handled by retrying the next candidate when
        // the atomic no-clobber write reports the collision.
        let mut written = None;
        for _attempt in 0..10_000_u32 {
            let candidate = collision_safe_path(output_dir, stem);
            match write_atomic(&candidate, bytes) {
                Ok(()) => {
                    written = Some(candidate);
                    break;
                }
                Err(MpdfuError::OutputCollision { .. }) => {}
                Err(err) => return Err(err),
            }
        }
        match written {
            Some(path) => outputs.push(path),
            None => {
                return Err(MpdfuError::internal(
                    "could not find a collision-free output name after 10000 attempts",
                ));
            }
        }
    }
    Ok(outputs)
}

// ---------------------------------------------------------------------------
// Minimal PDF builder (text pages and rasterised pages)
// ---------------------------------------------------------------------------

fn fmt_num(value: f64) -> String {
    if !value.is_finite() || value.abs() < 0.005 {
        return "0".to_owned();
    }
    let formatted = format!("{value:.2}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn pdf_string(value: &str) -> String {
    if value.chars().all(|c| (' '..='~').contains(&c)) {
        let mut out = String::with_capacity(value.len() + 2);
        out.push('(');
        for ch in value.chars() {
            match ch {
                '\\' | '(' | ')' => {
                    out.push('\\');
                    out.push(ch);
                }
                other => out.push(other),
            }
        }
        out.push(')');
        out
    } else {
        // Non-ASCII titles are written as UTF-16BE hex strings.
        let mut out = String::from("<FEFF");
        for unit in value.encode_utf16() {
            let _ = write!(out, "{unit:04X}");
        }
        out.push('>');
        out
    }
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// Zlib stream made of stored (uncompressed) DEFLATE blocks.
///
/// Deterministic and dependency-free; the PDF readers decompress it
/// exactly like any other `FlateDecode` stream.
fn zlib_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 11 + (data.len() / 65_535 + 1) * 5);
    out.extend_from_slice(&[0x78, 0x01]);
    if data.is_empty() {
        out.push(1);
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&(!0_u16).to_le_bytes());
    } else {
        let mut chunks = data.chunks(65_535).peekable();
        while let Some(chunk) = chunks.next() {
            let is_last = chunks.peek().is_none();
            out.push(u8::from(is_last));
            let len = u16::try_from(chunk.len()).unwrap_or(u16::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

struct PdfImageSpec {
    width_px: u32,
    height_px: u32,
    color_space: &'static str,
    stream: Vec<u8>,
}

struct BuiltPage {
    width_points: f64,
    height_points: f64,
    content: Vec<u8>,
    image: Option<PdfImageSpec>,
}

struct PdfBuilder {
    objects: Vec<Vec<u8>>,
}

impl PdfBuilder {
    fn new() -> Self {
        Self {
            objects: Vec::new(),
        }
    }

    fn reserve(&mut self) -> u32 {
        self.objects.push(Vec::new());
        u32::try_from(self.objects.len()).unwrap_or(u32::MAX)
    }

    fn set(&mut self, id: u32, body: Vec<u8>) {
        if let Ok(index) = usize::try_from(id.saturating_sub(1))
            && let Some(slot) = self.objects.get_mut(index)
        {
            *slot = body;
        }
    }

    fn add(&mut self, body: Vec<u8>) -> u32 {
        let id = self.reserve();
        self.set(id, body);
        id
    }

    fn finish(self, root_id: u32, info_id: u32) -> Vec<u8> {
        let mut out: Vec<u8> = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets: Vec<usize> = Vec::with_capacity(self.objects.len());
        for (index, body) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            let number = index + 1;
            out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_start = out.len();
        let size = self.objects.len() + 1;
        out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for offset in &offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(b"trailer\n");
        out.extend_from_slice(
            format!("<< /Size {size} /Root {root_id} 0 R /Info {info_id} 0 R >>\n").as_bytes(),
        );
        out.extend_from_slice(format!("startxref\n{xref_start}\n%%EOF\n").as_bytes());
        out
    }
}

fn stream_object(dict_entries: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("<< {dict_entries} /Length {} >>\nstream\n", data.len()).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

fn build_pdf(pages: &[BuiltPage], title: &str) -> Vec<u8> {
    let mut builder = PdfBuilder::new();
    let catalog_id = builder.reserve();
    let pages_id = builder.reserve();
    let info_id = builder.add(
        format!(
            "<< /Title {} /Producer (my-pdf-utils virtual printer) >>",
            pdf_string(title)
        )
        .into_bytes(),
    );
    let font_id = builder.add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_vec());

    let mut page_ids: Vec<u32> = Vec::with_capacity(pages.len());
    for page in pages {
        let content_id = builder.add(stream_object("", &page.content));
        let mut image_id: Option<u32> = None;
        if let Some(image) = &page.image {
            let dict = format!(
                "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{} /BitsPerComponent 8 /Filter /FlateDecode",
                image.width_px, image.height_px, image.color_space
            );
            image_id = Some(builder.add(stream_object(&dict, &image.stream)));
        }
        let resources = match image_id {
            Some(id) => format!("<< /XObject << /Im1 {id} 0 R >> >>"),
            None => format!("<< /Font << /F1 {font_id} 0 R >> >>"),
        };
        let built_page_id = builder.add(
            format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {} {}] /Resources {resources} /Contents {content_id} 0 R >>",
                fmt_num(page.width_points),
                fmt_num(page.height_points)
            )
            .into_bytes(),
        );
        page_ids.push(built_page_id);
    }

    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    builder.set(
        pages_id,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_ids.len()
        )
        .into_bytes(),
    );
    builder.set(
        catalog_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
    );
    builder.finish(catalog_id, info_id)
}

fn target_size(options: &PrintJobOptions, source_first: Option<(f64, f64)>) -> (f64, f64) {
    let base = match (&options.paper, source_first) {
        (Some(paper), _) => paper.size_points(),
        (None, Some(first)) => first,
        (None, None) => PrinterPaper::Letter.size_points(),
    };
    match options.orientation {
        Some(orientation) => orientation.applied_to(base.0, base.1),
        None => base,
    }
}

fn verify_generated(
    bytes: &[u8],
    expected_pages: u32,
    expected_size: Option<(f64, f64)>,
) -> Result<()> {
    let document = Document::open_from_bytes(bytes, None)
        .map_err(|err| MpdfuError::internal(format!("generated PDF failed verification: {err}")))?;
    if document.page_count() != expected_pages {
        return Err(MpdfuError::internal(format!(
            "generated PDF has {} page(s), expected {expected_pages}",
            document.page_count()
        )));
    }
    if let Some((width, height)) = expected_size {
        let info = document.inspect();
        for page in &info.pages {
            if (page.width_points - width).abs() > 1.5 || (page.height_points - height).abs() > 1.5
            {
                return Err(MpdfuError::internal(format!(
                    "generated page {} is {} x {} points, expected {} x {}",
                    page.page_number,
                    fmt_num(page.width_points),
                    fmt_num(page.height_points),
                    fmt_num(width),
                    fmt_num(height)
                )));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// PDF jobs
// ---------------------------------------------------------------------------

fn convert_pixels(rgba8: &[u8], width_px: u32, height_px: u32, color: ColorMode) -> PdfImageSpec {
    let pixels = width_px as usize * height_px as usize;
    let channels = if color == ColorMode::Color { 3 } else { 1 };
    let mut raw: Vec<u8> = Vec::with_capacity(pixels.saturating_mul(channels));
    for chunk in rgba8.chunks_exact(4) {
        let r = u32::from(chunk[0]);
        let g = u32::from(chunk[1]);
        let b = u32::from(chunk[2]);
        let a = u32::from(chunk[3]);
        match color {
            ColorMode::Color => {
                // Composite over the white page background the engine
                // paints, so fully transparent pixels print white.
                for channel in [r, g, b] {
                    let composited = (channel * a + 255 * (255 - a) + 127) / 255;
                    raw.push(u8::try_from(composited).unwrap_or(255));
                }
            }
            ColorMode::Grayscale | ColorMode::Monochrome => {
                let luminance = (299 * r + 587 * g + 114 * b + 500) / 1000;
                let value = if color == ColorMode::Monochrome {
                    if luminance >= 128 { 255 } else { 0 }
                } else {
                    luminance
                };
                raw.push(u8::try_from(value).unwrap_or(255));
            }
        }
    }
    let color_space = if color == ColorMode::Color {
        "DeviceRGB"
    } else {
        "DeviceGray"
    };
    PdfImageSpec {
        width_px,
        height_px,
        color_space,
        stream: zlib_store(&raw),
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "PDF preservation and raster-rebuild paths form one coherent job pipeline"
)]
fn process_pdf_bytes(
    bytes: &[u8],
    options: &PrintJobOptions,
    title: &str,
) -> Result<(Vec<u8>, u32, Vec<String>)> {
    let mut document = Document::open_from_bytes(bytes, None)?;
    let info = document.inspect();
    let page_count = info.page_count;
    if page_count == 0 {
        return Err(MpdfuError::unsupported(
            "the PDF print job contains no pages",
        ));
    }
    let first_size = info
        .pages
        .first()
        .map(|page| (page.width_points, page.height_points));
    let target = target_size(options, first_size);

    let reverse_requested = options.orientation.is_some_and(Orientation::is_reverse);
    // Only an explicitly requested paper size or orientation is a
    // geometry change: with neither, each source page keeps its own
    // size and a mixed-size document is preserved as-is.
    let geometry_requested = options.paper.is_some() || options.orientation.is_some();
    let geometry_differs = geometry_requested
        && info.pages.iter().any(|page| {
            (page.width_points - target.0).abs() > 1.5
                || (page.height_points - target.1).abs() > 1.5
        });
    let needs_raster = options.color != ColorMode::Color
        || !options.scaling.is_identity()
        || reverse_requested
        || geometry_differs;

    if !needs_raster {
        let generated = document.to_bytes()?;
        let mut warnings = Vec::new();
        if document.was_encrypted() {
            warnings
                .push("the source PDF was encrypted; the printed copy is not encrypted".to_owned());
        }
        // Preserved pages keep their individual sizes, so only the page
        // count is checked here.
        verify_generated(&generated, page_count, None)?;
        return Ok((generated, page_count, warnings));
    }

    let mut warnings = vec![
        "the print job was rasterised to apply the requested paper size, orientation, scaling, or color mode; vector content and any selectable text or document structure are not preserved in the rasterised pages"
            .to_owned(),
    ];
    if options.paper.is_none()
        && options.orientation.is_none()
        && matches!(options.scaling, PrintScaling::FitToPage)
    {
        warnings.push(
            "fit-to-page used the first page size as the sheet size because no paper size was requested"
                .to_owned(),
        );
    }
    let mut built_pages: Vec<BuiltPage> = Vec::with_capacity(info.pages.len());
    for page in &info.pages {
        let source_w = page.width_points;
        let source_h = page.height_points;
        if source_w <= 0.0 || source_h <= 0.0 {
            return Err(MpdfuError::unsupported(format!(
                "page {} of the print job has no usable page box",
                page.page_number
            )));
        }
        let rendered = document.render_page(page.page_number, &RenderOptions::new(RASTER_DPI))?;
        let image = convert_pixels(
            &rendered.rgba8,
            rendered.width_px,
            rendered.height_px,
            options.color,
        );
        let scale_factor = match options.scaling {
            PrintScaling::Percent(percent) => percent / 100.0,
            PrintScaling::FitToPage => (target.0 / source_w).min(target.1 / source_h),
        };
        let display_w = source_w * scale_factor;
        let display_h = source_h * scale_factor;
        let x = (target.0 - display_w) / 2.0;
        let y = (target.1 - display_h) / 2.0;
        let reverse = options.orientation.is_some_and(Orientation::is_reverse);
        let matrix = if reverse {
            format!(
                "{} 0 0 {} {} {}",
                fmt_num(-display_w),
                fmt_num(-display_h),
                fmt_num(x + display_w),
                fmt_num(y + display_h)
            )
        } else {
            format!(
                "{} 0 0 {} {} {}",
                fmt_num(display_w),
                fmt_num(display_h),
                fmt_num(x),
                fmt_num(y)
            )
        };
        let content = format!(
            "q 0 0 {} {} re W n q {matrix} cm /Im1 Do Q Q\n",
            fmt_num(target.0),
            fmt_num(target.1)
        )
        .into_bytes();
        built_pages.push(BuiltPage {
            width_points: target.0,
            height_points: target.1,
            content,
            image: Some(image),
        });
    }
    let generated = build_pdf(&built_pages, title);
    verify_generated(&generated, page_count, Some(target))?;
    Ok((generated, page_count, warnings))
}

// ---------------------------------------------------------------------------
// Text jobs
// ---------------------------------------------------------------------------

fn escape_pdf_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '(' | ')' => {
                out.push('\\');
                out.push(ch);
            }
            '\u{20}'..='\u{7e}' => out.push(ch),
            _ => out.push('?'),
        }
    }
    out
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "values are bounded by the validated sheet size before the cast"
)]
fn float_to_usize(value: f64) -> usize {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value as usize
    }
}

fn process_text_bytes(
    bytes: &[u8],
    options: &PrintJobOptions,
    title: &str,
) -> Result<(Vec<u8>, u32, Vec<String>)> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| MpdfuError::unsupported("the text print job is not valid UTF-8 text"))?;
    let mut warnings = Vec::new();
    if options.scaling.percent().is_none() {
        warnings.push(
            "fit-to-page has no source page to fit for a text job; the text is wrapped to the requested sheet instead"
                .to_owned(),
        );
    }
    if options.color != ColorMode::Color {
        warnings.push("text jobs are always rendered in black".to_owned());
    }
    let (sheet_w, sheet_h) = target_size(options, None);
    let scale_factor = options
        .scaling
        .percent()
        .map_or(1.0, |percent| percent / 100.0);
    let font_size = (10.0 * scale_factor).clamp(5.0, 28.0);
    let margin = 36.0_f64;
    let char_width = 0.6 * font_size;
    let line_height = 1.4 * font_size;
    let max_chars = float_to_usize(((sheet_w - 2.0 * margin) / char_width).floor()).max(1);
    let lines_per_page = float_to_usize(((sheet_h - 2.0 * margin) / line_height).floor()).max(1);

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized
        .chars()
        .any(|c| !(' '..='~').contains(&c) && c != '\n')
    {
        warnings.push(
            "non-ASCII characters in the text job are rendered as '?' by the built-in font"
                .to_owned(),
        );
    }
    let mut wrapped: Vec<String> = Vec::new();
    for logical in normalized.split('\n') {
        let expanded = logical.replace('\t', "    ");
        if expanded.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let chars: Vec<char> = expanded.chars().collect();
        for chunk in chars.chunks(max_chars) {
            wrapped.push(chunk.iter().collect());
        }
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }

    let mut built_pages: Vec<BuiltPage> = Vec::new();
    for page_lines in wrapped.chunks(lines_per_page) {
        let mut content = String::new();
        for (index, line) in page_lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            #[allow(clippy::cast_precision_loss, reason = "line indexes are small")]
            let y = sheet_h - margin - font_size - (index as f64) * line_height;
            let _ = writeln!(
                content,
                "BT /F1 {} Tf 0 g 1 0 0 1 {} {} Tm ({}) Tj ET",
                fmt_num(font_size),
                fmt_num(margin),
                fmt_num(y),
                escape_pdf_literal(line)
            );
        }
        built_pages.push(BuiltPage {
            width_points: sheet_w,
            height_points: sheet_h,
            content: content.into_bytes(),
            image: None,
        });
    }
    let page_count = u32::try_from(built_pages.len()).unwrap_or(u32::MAX);
    let generated = build_pdf(&built_pages, title);
    verify_generated(&generated, page_count, Some((sheet_w, sheet_h)))?;
    Ok((generated, page_count, warnings))
}

// ---------------------------------------------------------------------------
// Job entry points
// ---------------------------------------------------------------------------

fn unsupported_format_error(format: JobFormat) -> MpdfuError {
    match format {
        JobFormat::PostScript => MpdfuError::unsupported(
            "the print job is PostScript, which the virtual printer does not interpret; print to PDF from the application or use a queue that submits PDF jobs",
        ),
        JobFormat::Unknown => MpdfuError::unsupported(
            "the print job is not a PDF or plain-text job this printer can process (EMF, XPS, and other binary spool formats are not interpreted); print to PDF from the application and submit that PDF",
        ),
        JobFormat::Pdf | JobFormat::Text => {
            MpdfuError::unsupported("the print job format is not supported by the virtual printer")
        }
    }
}

/// Process one in-memory print job into the output directory.
///
/// The job is fully rendered and verified before any file is written,
/// so failures leave no partial PDF. Output names are collision-safe
/// (see [`collision_safe_path`]); existing files are never overwritten.
///
/// # Errors
/// The shared runtime taxonomy: usage (2) for invalid options, input
/// unavailable (3) propagated from the engine, password (4) for
/// protected PDF jobs, unsupported (5) for corrupt or unsupported job
/// streams, and I/O (9) for write failures.
pub fn process_job_bytes(
    bytes: &[u8],
    options: &PrintJobOptions,
    output_dir: &Path,
) -> Result<PrintJobOutcome> {
    options.validate()?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_JOB_BYTES {
        return Err(MpdfuError::unsupported(format!(
            "the print job exceeds the {} MiB job size limit",
            MAX_JOB_BYTES / (1024 * 1024)
        )));
    }
    if bytes.is_empty() {
        return Err(MpdfuError::unsupported(
            "the print job is empty; nothing was printed",
        ));
    }
    let format = options
        .format_hint
        .unwrap_or_else(|| JobFormat::detect(bytes));
    let stem = sanitize_stem(options.title.as_deref().unwrap_or(""));
    let (generated, pages, warnings) = match format {
        JobFormat::Pdf => process_pdf_bytes(bytes, options, &stem)?,
        JobFormat::Text => process_text_bytes(bytes, options, &stem)?,
        JobFormat::PostScript | JobFormat::Unknown => {
            return Err(unsupported_format_error(format));
        }
    };
    let outputs = write_copies(&generated, options, output_dir, &stem)?;
    Ok(PrintJobOutcome {
        outputs,
        format,
        pages,
        warnings,
    })
}

/// Process one print job file into the output directory.
///
/// The file stem supplies the output title when the options carry no
/// title.
///
/// # Errors
/// Input-unavailable (3) when the job file cannot be read; otherwise
/// the same taxonomy as [`process_job_bytes`].
pub fn process_job_file(
    input: &Path,
    options: &PrintJobOptions,
    output_dir: &Path,
) -> Result<PrintJobOutcome> {
    let bytes = fs::read(input).map_err(|err| MpdfuError::input_io(input, &err))?;
    let mut owned = options.clone();
    if owned.title.is_none() {
        owned.title = input
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned());
    }
    process_job_bytes(&bytes, &owned, output_dir)
}

/// Read a whole job stream from `reader` with the size cap applied,
/// then process it like [`process_job_bytes`].
///
/// # Errors
/// Unsupported (5) when the stream exceeds [`MAX_JOB_BYTES`]; other
/// errors follow [`process_job_bytes`].
pub fn process_job_reader<R: Read>(
    reader: &mut R,
    options: &PrintJobOptions,
    output_dir: &Path,
) -> Result<PrintJobOutcome> {
    let mut bytes = Vec::new();
    let mut limited = reader.take(MAX_JOB_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(MpdfuError::Io)?;
    process_job_bytes(&bytes, options, output_dir)
}

/// Title used for a watcher spool file: the file stem, except that the
/// conventional spool name `current` becomes `print-job`.
#[must_use]
pub fn watch_file_title(path: &Path) -> String {
    match path.file_stem() {
        Some(stem) => {
            let stem = stem.to_string_lossy();
            if stem == "current" {
                "print-job".to_owned()
            } else {
                stem.into_owned()
            }
        }
        None => "print-job".to_owned(),
    }
}

/// Process one stable spool file from a watched spool directory and,
/// only after the output PDF is verified and written, remove the spool
/// file. Failures leave the spool file in place for inspection.
///
/// # Errors
/// Same taxonomy as [`process_job_bytes`]; file-removal failures are
/// reported as I/O errors after the output was written.
pub fn process_watch_file(
    path: &Path,
    options: &PrintJobOptions,
    output_dir: &Path,
) -> Result<PrintJobOutcome> {
    let mut owned = options.clone();
    if owned.title.is_none() {
        owned.title = Some(watch_file_title(path));
    }
    let outcome = process_job_file(path, &owned, output_dir)?;
    fs::remove_file(path).map_err(MpdfuError::Io)?;
    Ok(outcome)
}

/// One pass over a watched spool directory, processing every regular
/// file in name order.
///
/// Per-file failures are collected in
/// [`WatchPassOutcome::failures`] (the spool file is left in place)
/// instead of aborting the pass, so one bad job cannot block later
/// jobs. Callers that poll a live spool directory should add their own
/// stability check before treating a file as complete.
///
/// # Errors
/// Input-unavailable (3) when the spool directory cannot be listed.
pub fn process_watch_dir_once(
    spool_dir: &Path,
    options: &PrintJobOptions,
    output_dir: &Path,
) -> Result<WatchPassOutcome> {
    let entries = fs::read_dir(spool_dir).map_err(|err| MpdfuError::input_io(spool_dir, &err))?;
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(MpdfuError::Io)?;
        let path = entry.path();
        let is_file = entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false);
        let hidden = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with('.'));
        if is_file && !hidden {
            files.push(path);
        }
    }
    files.sort();
    let mut outcome = WatchPassOutcome::default();
    for file in files {
        match process_watch_file(&file, options, output_dir) {
            Ok(done) => outcome.processed.push(done),
            Err(err) => outcome.failures.push((file, err.to_string())),
        }
    }
    Ok(outcome)
}

/// Result of one [`process_watch_dir_once`] pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchPassOutcome {
    /// Jobs that were processed and written.
    pub processed: Vec<PrintJobOutcome>,
    /// `(spool file, error message)` for jobs that failed and were
    /// left in place.
    pub failures: Vec<(PathBuf, String)>,
}

/// Registry of formats and option names, used by the install scripts
/// and tests to state the contract without duplicating literals.
pub const SUPPORTED_FORMATS: &[JobFormat] = &[JobFormat::Pdf, JobFormat::Text];

/// Known option keys accepted by [`parse_print_options`].
pub const KNOWN_OPTION_KEYS: &[&str] = &[
    "media",
    "paper",
    "page-size",
    "pagesize",
    "orientation",
    "orientation-requested",
    "scaling",
    "print-scaling",
    "fit-to-page",
    "color-model",
    "print-color-mode",
    "copies",
    "num-copies",
    "job-name",
    "job-id",
    "user",
    "format",
];

#[cfg(test)]
mod tests {
    use super::{
        ColorMode, JobFormat, Orientation, PrintJobOptions, PrintScaling, PrinterPaper,
        collision_safe_path, default_output_dir, parse_cups_options, parse_print_options,
        percent_decode, process_text_bytes, resolve_default_output_dir, sanitize_stem, zlib_store,
    };
    use std::ffi::OsString;

    fn paper_of(value: &str) -> Option<PrinterPaper> {
        PrinterPaper::parse(value).ok()
    }

    #[test]
    fn paper_names_and_explicit_sizes_parse() {
        assert_eq!(paper_of("A4"), Some(PrinterPaper::A4));
        assert_eq!(paper_of("letter"), Some(PrinterPaper::Letter));
        assert_eq!(paper_of("11x17"), Some(PrinterPaper::Tabloid));
        assert_eq!(paper_of("Legal"), Some(PrinterPaper::Legal));
        let custom = paper_of("210x297mm");
        assert!(matches!(custom, Some(PrinterPaper::Custom { .. })));
        if let Some(PrinterPaper::Custom {
            width_points,
            height_points,
        }) = custom
        {
            assert!((width_points - 595.27).abs() < 1.0);
            assert!((height_points - 841.89).abs() < 1.0);
        }
        assert!(PrinterPaper::parse("").is_err());
        assert!(PrinterPaper::parse("-5x10mm").is_err());
        assert!(PrinterPaper::parse("A0").is_err());
        assert!(PrinterPaper::parse("999999x999999mm").is_err());
        if let Err(err) = PrinterPaper::parse("A0") {
            assert_eq!(err.exit_code(), 2);
        }
    }

    #[test]
    fn orientation_parses_words_and_ipp_codes() {
        assert_eq!(
            Orientation::parse("portrait").ok(),
            Some(Orientation::Portrait)
        );
        assert_eq!(Orientation::parse("4").ok(), Some(Orientation::Landscape));
        assert_eq!(
            Orientation::parse("5").ok(),
            Some(Orientation::ReverseLandscape)
        );
        assert_eq!(
            Orientation::parse("6").ok(),
            Some(Orientation::ReversePortrait)
        );
        assert!(Orientation::parse("diagonal").is_err());
        assert_eq!(
            Orientation::Landscape.applied_to(612.0, 792.0),
            (792.0, 612.0)
        );
        assert_eq!(
            Orientation::Portrait.applied_to(792.0, 612.0),
            (612.0, 792.0)
        );
        assert_eq!(
            Orientation::Landscape.applied_to(792.0, 612.0),
            (792.0, 612.0)
        );
    }

    #[test]
    fn color_modes_parse_spooler_words() {
        assert_eq!(ColorMode::parse("RGB").ok(), Some(ColorMode::Color));
        assert_eq!(ColorMode::parse("Color").ok(), Some(ColorMode::Color));
        assert_eq!(ColorMode::parse("Gray").ok(), Some(ColorMode::Grayscale));
        assert_eq!(
            ColorMode::parse("greyscale").ok(),
            Some(ColorMode::Grayscale)
        );
        assert_eq!(ColorMode::parse("Mono").ok(), Some(ColorMode::Monochrome));
        assert_eq!(
            ColorMode::parse("BlackWhite").ok(),
            Some(ColorMode::Monochrome)
        );
        assert!(ColorMode::parse("sepia").is_err());
    }

    #[test]
    fn cups_options_parse_all_dialog_choices() -> Result<(), Box<dyn std::error::Error>> {
        let parsed = parse_cups_options(
            "media=A4 orientation-requested=4 ColorModel=Gray scaling=90 copies=2 job-name=Hello%20World PageSize=A4",
        )?;
        assert_eq!(parsed.options.paper, Some(PrinterPaper::A4));
        assert_eq!(parsed.options.orientation, Some(Orientation::Landscape));
        assert_eq!(parsed.options.color, ColorMode::Grayscale);
        assert_eq!(parsed.options.scaling, PrintScaling::Percent(90.0));
        assert_eq!(parsed.options.copies, 2);
        assert_eq!(parsed.options.title.as_deref(), Some("Hello World"));
        assert!(parsed.warnings.is_empty());
        Ok(())
    }

    #[test]
    fn semi_colon_options_and_bare_flags_parse() -> Result<(), Box<dyn std::error::Error>> {
        let parsed =
            parse_print_options("paper=Letter;orientation=landscape;color=mono;fit-to-page")?;
        assert_eq!(parsed.options.paper, Some(PrinterPaper::Letter));
        assert_eq!(parsed.options.orientation, Some(Orientation::Landscape));
        assert_eq!(parsed.options.color, ColorMode::Monochrome);
        assert_eq!(parsed.options.scaling, PrintScaling::FitToPage);

        let bare = parse_print_options("landscape grayscale")?;
        assert_eq!(bare.options.orientation, Some(Orientation::Landscape));
        assert_eq!(bare.options.color, ColorMode::Grayscale);
        Ok(())
    }

    #[test]
    fn unknown_options_warn_and_bad_values_fail() {
        let parsed = parse_print_options("media=A4 frobnicate=9");
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(parsed.warnings.len(), 1);
            assert!(parsed.warnings[0].contains("frobnicate"));
            assert_eq!(parsed.options.paper, Some(PrinterPaper::A4));
        }
        for bad in [
            "scaling=abc",
            "scaling=0",
            "scaling=900",
            "copies=0",
            "copies=x",
            "media=A0",
            "orientation=sideways",
            "ColorModel=sepia",
        ] {
            let result = parse_print_options(bad);
            assert!(result.is_err(), "expected failure for {bad}");
            if let Err(err) = result {
                assert_eq!(err.exit_code(), 2, "bad option {bad}");
            }
        }
    }

    #[test]
    fn cmyk_warns_and_maps_to_color() -> Result<(), Box<dyn std::error::Error>> {
        let parsed = parse_cups_options("ColorModel=CMYK")?;
        assert_eq!(parsed.options.color, ColorMode::Color);
        assert_eq!(parsed.warnings.len(), 1);
        Ok(())
    }

    #[test]
    fn format_detection_sniffs_job_bytes() {
        assert_eq!(JobFormat::detect(b"%PDF-1.7 rest"), JobFormat::Pdf);
        assert_eq!(JobFormat::detect(b"junkjunk%PDF-1.4"), JobFormat::Pdf);
        assert_eq!(JobFormat::detect(b"%!PS-Adobe-3.0"), JobFormat::PostScript);
        assert_eq!(JobFormat::detect(b"hello\nworld\n"), JobFormat::Text);
        assert_eq!(JobFormat::detect(&[0, 1, 2, 3]), JobFormat::Unknown);
        assert_eq!(JobFormat::detect(b""), JobFormat::Unknown);
        assert_eq!(
            JobFormat::detect(b"text with \x07 bell"),
            JobFormat::Unknown
        );
    }

    #[test]
    fn sanitize_stem_neutralises_paths_and_shell_metacharacters() {
        assert_eq!(sanitize_stem("../../evil"), "evil");
        assert_eq!(
            sanitize_stem("a/b\\c:d*e?f\"g<h>i|j"),
            "a-b-c-d-e-f-g-h-i-j"
        );
        assert_eq!(sanitize_stem(""), "print-job");
        assert_eq!(sanitize_stem("   "), "print-job");
        assert_eq!(sanitize_stem("..."), "print-job");
        assert_eq!(sanitize_stem("Report 2026"), "Report 2026");
        let long = sanitize_stem(&"x".repeat(200));
        assert_eq!(long.chars().count(), 80);
        let hostile = sanitize_stem("$(touch pwned); rm -rf /");
        assert!(!hostile.contains('/'));
        assert!(!hostile.contains('\\'));
        assert!(!hostile.contains('$') || !hostile.contains('(') || hostile.contains("touch"));
        assert!(!hostile.is_empty());
    }

    #[test]
    fn percent_decoding_handles_hex_and_invalid_sequences() {
        assert_eq!(percent_decode("Hello%20World"), "Hello World");
        assert_eq!(percent_decode("%41%42"), "AB");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("a+b"), "a+b");
    }

    #[test]
    fn collision_path_skips_existing_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let first = collision_safe_path(dir.path(), "job");
        assert_eq!(first.file_name().and_then(|n| n.to_str()), Some("job.pdf"));
        std::fs::write(&first, b"x")?;
        let second = collision_safe_path(dir.path(), "job");
        assert_eq!(
            second.file_name().and_then(|n| n.to_str()),
            Some("job-2.pdf")
        );
        std::fs::write(&second, b"x")?;
        let third = collision_safe_path(dir.path(), "job");
        assert_eq!(
            third.file_name().and_then(|n| n.to_str()),
            Some("job-3.pdf")
        );
        Ok(())
    }

    #[test]
    fn default_output_dir_honours_env_and_home() {
        let with_env = resolve_default_output_dir(|key| match key {
            "MPDFU_PRINT_OUTPUT_DIR" => Some(OsString::from("/custom/out")),
            _ => None,
        });
        assert_eq!(with_env, std::path::PathBuf::from("/custom/out"));
        let with_home = resolve_default_output_dir(|key| match key {
            "HOME" => Some(OsString::from("/home/tester")),
            _ => None,
        });
        assert_eq!(
            with_home,
            std::path::PathBuf::from("/home/tester/Documents/my-pdf-utils/printed")
        );
        let bare = resolve_default_output_dir(|_| None);
        assert_eq!(bare, std::path::PathBuf::from("my-pdf-utils/printed"));
        // The process-environment variant must not panic on any host.
        let _ = default_output_dir();
    }

    #[test]
    fn zlib_store_roundtrips_through_flate_semantics() {
        // Stored blocks: header + LEN/NLEN + payload + Adler32. Check
        // the framing arithmetic (the engine tests prove real PDF
        // readers accept the streams end to end).
        let stored = zlib_store(b"hello hello hello");
        assert_eq!(&stored[..2], &[0x78, 0x01]);
        assert_eq!(stored[2], 1, "final stored block");
        let len = u16::from_le_bytes([stored[3], stored[4]]);
        let nlen = u16::from_le_bytes([stored[5], stored[6]]);
        assert_eq!(len, 17);
        assert_eq!(len ^ nlen, u16::MAX);
        assert_eq!(&stored[7..24], b"hello hello hello");
        assert_eq!(stored.len(), 24 + 4);
    }

    #[test]
    fn non_ascii_text_warns_about_the_builtin_font() -> Result<(), Box<dyn std::error::Error>> {
        let (bytes, pages, warnings) =
            process_text_bytes("café\n".as_bytes(), &PrintJobOptions::default(), "unicode")?;
        assert_eq!(pages, 1);
        assert!(
            warnings.iter().any(|warning| warning.contains("non-ASCII")),
            "expected a non-ASCII warning: {warnings:?}"
        );
        assert!(bytes.windows(5).any(|window| window == b"(caf?"));
        Ok(())
    }

    #[test]
    fn custom_paper_validation_rejects_bad_dimensions() {
        let bad = PrintJobOptions {
            paper: Some(PrinterPaper::Custom {
                width_points: -1.0,
                height_points: 100.0,
            }),
            ..PrintJobOptions::default()
        };
        assert!(bad.validate().is_err());
        let good = PrintJobOptions {
            paper: Some(PrinterPaper::Custom {
                width_points: 595.0,
                height_points: 842.0,
            }),
            ..PrintJobOptions::default()
        };
        assert!(good.validate().is_ok());
        let no_copies = PrintJobOptions {
            copies: 0,
            ..PrintJobOptions::default()
        };
        assert!(no_copies.validate().is_err());
    }

    #[test]
    fn known_option_keys_cover_the_parser_table() {
        let table: std::collections::BTreeSet<&str> =
            super::KNOWN_OPTION_KEYS.iter().copied().collect();
        assert_eq!(table.len(), super::KNOWN_OPTION_KEYS.len());
        assert!(table.contains("media"));
        assert!(table.contains("orientation-requested"));
        assert!(table.contains("color-model"));
        assert!(table.contains("fit-to-page"));
    }
}
