//! Image-to-PDF creation domain.
//!
//! Raster images (PNG, JPEG, TIFF — including multi-page TIFF — BMP and WebP)
//! are decoded locally, ordered deterministically, placed on a chosen page
//! geometry, and written as one verified PDF. No OCR engine is linked here:
//! an optional [`OcrAssistant`] (implemented by a frontend as a subprocess to
//! the local `ocr` verb) turns the built image-only PDF into a searchable one
//! in the same run.
//!
//! The page builder is intentionally small and dependency-free. It emits a
//! valid PDF 1.7 with one Flate-compressed RGB image per page, fixed metadata
//! (no clock-derived bytes), and a trailer without random identifiers, so a
//! given task always serialises to identical bytes. The result is re-opened
//! through [`mpdfu_engine::Document`] before it is returned, so a corrupt or
//! half-built document never reaches an output path.

use std::fmt::Write as _;
use std::io::Cursor;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use image::ImageDecoder as _;
use image::{DynamicImage, GenericImageView, ImageReader};
use mpdfu_engine::{Document, MAX_IMAGE_PIXELS};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, OperationContext, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tiff::ColorType as TiffColorType;

use crate::printer::PrinterPaper;

/// Upper bound on the number of pages built by one image-to-PDF run.
pub const MAX_PAGES: u32 = 1000;

/// Upper bound on the summed pixels of all images in one run.
pub const MAX_TOTAL_PIXELS: u64 = MAX_IMAGE_PIXELS.saturating_mul(4);

/// Chroma difference from white below which a pixel counts as empty content
/// for crop-to-content.
const CROP_WHITE_THRESHOLD: i32 = 18;

/// Page size requested for the output.
#[derive(Debug, Clone, PartialEq)]
pub enum PageSizeOption {
    /// ISO A4 portrait (the default).
    A4,
    /// US Letter portrait.
    Letter,
    /// Explicit size in points, entered in portrait orientation.
    Custom {
        /// Portrait width in points.
        width_points: f64,
        /// Portrait height in points.
        height_points: f64,
    },
}

impl Default for PageSizeOption {
    fn default() -> Self {
        Self::A4
    }
}

impl PageSizeOption {
    /// Portrait size in points (`(width, height)`).
    #[must_use]
    pub fn portrait_points(&self) -> (f64, f64) {
        match self {
            Self::A4 => PrinterPaper::A4.size_points(),
            Self::Letter => PrinterPaper::Letter.size_points(),
            Self::Custom {
                width_points,
                height_points,
            } => (*width_points, *height_points),
        }
    }

    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::A4 => "a4",
            Self::Letter => "letter",
            Self::Custom { .. } => "custom",
        }
    }

    /// Parse a named page size or an explicit `<w>x<h>[mm|in|pt]` size.
    ///
    /// # Errors
    /// Usage error for an unknown name or malformed dimensions.
    pub fn parse(value: &str) -> Result<Self> {
        match PrinterPaper::parse(value)? {
            PrinterPaper::A4 => Ok(Self::A4),
            PrinterPaper::Letter => Ok(Self::Letter),
            PrinterPaper::Custom {
                width_points,
                height_points,
            } => Ok(Self::Custom {
                width_points,
                height_points,
            }),
            other => Err(MpdfuError::usage(format!(
                "unsupported image page size {other:?}: use a4, letter, or an explicit size such as 210x297mm"
            ))),
        }
    }
}

/// Page orientation applied to [`PageSizeOption`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageOrientation {
    /// Upright page (the default).
    #[default]
    Portrait,
    /// Long axis horizontal.
    Landscape,
}

impl PageOrientation {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
        }
    }

    /// Parse an orientation word.
    ///
    /// # Errors
    /// Usage error for anything else.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "portrait" | "upright" => Ok(Self::Portrait),
            "landscape" => Ok(Self::Landscape),
            other => Err(MpdfuError::usage(format!(
                "unsupported page orientation '{other}': use portrait or landscape"
            ))),
        }
    }

    /// Apply to a portrait `(width, height)` pair.
    #[must_use]
    pub const fn applied_to(self, width: f64, height: f64) -> (f64, f64) {
        match self {
            Self::Portrait => (width, height),
            Self::Landscape => (height, width),
        }
    }
}

/// How each decoded image is placed on its page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FitMode {
    /// Scale preserving aspect ratio to fit inside the margins (the default).
    #[default]
    FitToPage,
    /// Place at native size derived from [`ImageLayout::actual_dpi`].
    ActualSize,
    /// Crop to the non-white content bounds, then fit to the page.
    CropToContent,
}

impl FitMode {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FitToPage => "fit",
            Self::ActualSize => "actual",
            Self::CropToContent => "crop",
        }
    }

    /// Parse a fit word.
    ///
    /// # Errors
    /// Usage error for anything else.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fit" | "fit-to-page" => Ok(Self::FitToPage),
            "actual" | "actual-size" | "none" => Ok(Self::ActualSize),
            "crop" | "crop-to-content" => Ok(Self::CropToContent),
            other => Err(MpdfuError::usage(format!(
                "unsupported fit mode '{other}': use fit, actual, or crop"
            ))),
        }
    }
}

/// Ordering of the input images in the resulting document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OrderMode {
    /// Sort by file name, byte-wise and case-insensitive (the default).
    #[default]
    FileName,
    /// Keep the order in which paths were supplied (explicit reorder).
    InputOrder,
}

impl OrderMode {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FileName => "name",
            Self::InputOrder => "input",
        }
    }

    /// Parse an ordering word.
    ///
    /// # Errors
    /// Usage error for anything else.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "name" | "filename" | "file-name" => Ok(Self::FileName),
            "input" | "order" | "explicit" => Ok(Self::InputOrder),
            other => Err(MpdfuError::usage(format!(
                "unsupported image ordering '{other}': use name or input"
            ))),
        }
    }
}

/// Layout controls shared by the CLI flags and the GUI form.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageLayout {
    /// Sheet size before orientation.
    pub page: PageSizeOption,
    /// Page orientation.
    pub orientation: PageOrientation,
    /// Uniform margin in points.
    pub margin_points: f64,
    /// Placement mode.
    pub fit: FitMode,
    /// DPI used by [`FitMode::ActualSize`] to convert pixels to points.
    pub actual_dpi: f64,
    /// Input ordering.
    pub order: OrderMode,
}

impl Default for ImageLayout {
    fn default() -> Self {
        Self {
            page: PageSizeOption::default(),
            orientation: PageOrientation::Portrait,
            margin_points: 36.0,
            fit: FitMode::FitToPage,
            actual_dpi: 300.0,
            order: OrderMode::FileName,
        }
    }
}

impl ImageLayout {
    /// Validate finite/positive numeric controls.
    ///
    /// # Errors
    /// Usage error when a numeric control is out of range.
    pub fn validate(&self) -> Result<()> {
        if !self.margin_points.is_finite() || !(0.0..=500.0).contains(&self.margin_points) {
            return Err(MpdfuError::usage(
                "margin must be a finite number of points between 0 and 500",
            ));
        }
        if !self.actual_dpi.is_finite() || !(1.0..=2400.0).contains(&self.actual_dpi) {
            return Err(MpdfuError::usage(
                "actual-size DPI must be finite and between 1 and 2400",
            ));
        }
        let (width, height) = self.page.portrait_points();
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(MpdfuError::usage("page size must be finite and positive"));
        }
        if let PageSizeOption::Custom {
            width_points,
            height_points,
        } = self.page
            && (width_points > 14_400.0 || height_points > 14_400.0)
        {
            return Err(MpdfuError::usage(
                "custom page size must be at most 14400 points per side",
            ));
        }
        Ok(())
    }
}

/// Optional local OCR settings for one image-to-PDF run.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrRequest {
    /// Language codes (comma/plus separated, e.g. `eng`).
    pub languages: String,
    /// Explicit local helper executable, if any.
    pub helper: Option<PathBuf>,
    /// Explicit local tessdata directory, if any.
    pub tessdata: Option<PathBuf>,
    /// Recognition DPI (72-600).
    pub dpi: u32,
}

impl Default for OcrRequest {
    fn default() -> Self {
        Self {
            languages: "eng".to_owned(),
            helper: None,
            tessdata: None,
            dpi: 300,
        }
    }
}

impl OcrRequest {
    /// Validate the request ranges.
    ///
    /// # Errors
    /// Usage error for an empty language list or an out-of-range DPI.
    pub fn validate(&self) -> Result<()> {
        if self
            .languages
            .split([',', '+'])
            .all(|s| s.trim().is_empty())
        {
            return Err(MpdfuError::usage("OCR needs at least one language code"));
        }
        if !(72..=600).contains(&self.dpi) {
            return Err(MpdfuError::usage("OCR DPI must be between 72 and 600"));
        }
        Ok(())
    }
}

/// One image-to-PDF job.
#[derive(Debug, Clone, PartialEq)]
pub struct Image2PdfTask {
    /// Input image paths, in supplied order.
    pub inputs: Vec<PathBuf>,
    /// Base stem used for deterministic naming (`None` derives from first input).
    pub base_stem: Option<String>,
    /// Layout controls.
    pub layout: ImageLayout,
    /// Optional OCR settings; `None` means no text layer is added.
    pub ocr: Option<OcrRequest>,
}

impl Image2PdfTask {
    /// Build a task from `inputs` with default layout and no OCR.
    #[must_use]
    pub fn new(inputs: Vec<PathBuf>) -> Self {
        Self {
            inputs,
            base_stem: None,
            layout: ImageLayout::default(),
            ocr: None,
        }
    }

    /// Validate the task before any image is decoded.
    ///
    /// # Errors
    /// Usage error for no inputs, too many pages, or invalid controls.
    pub fn validate(&self) -> Result<()> {
        if self.inputs.is_empty() {
            return Err(MpdfuError::usage("image2pdf needs at least one image file"));
        }
        if self.inputs.len() > usize::try_from(MAX_PAGES).unwrap_or(usize::MAX) {
            return Err(MpdfuError::usage(format!(
                "image2pdf accepts at most {MAX_PAGES} input files"
            )));
        }
        self.layout.validate()?;
        if let Some(ocr) = &self.ocr {
            ocr.validate()?;
        }
        Ok(())
    }
}

/// A decoded raster image in memory.
#[derive(Debug, Clone)]
struct DecodedImage {
    /// Source path (used in diagnostics).
    source: PathBuf,
    /// RGBA8 pixels, row-major, top-left origin.
    rgba: Vec<u8>,
    /// Pixel width.
    width: u32,
    /// Pixel height.
    height: u32,
}

impl DecodedImage {
    fn pixels(&self) -> u64 {
        u64::from(self.width).saturating_mul(u64::from(self.height))
    }
}

/// The geometry of one placed page, exposed for tests and JSON results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PagePlacement {
    /// 1-based page number.
    pub page: u32,
    /// Source image path.
    pub source: String,
    /// `MediaBox` width in points.
    pub page_width: f64,
    /// `MediaBox` height in points.
    pub page_height: f64,
    /// Image draw width in points.
    pub draw_width: f64,
    /// Image draw height in points.
    pub draw_height: f64,
    /// Image lower-left x in points.
    pub draw_x: f64,
    /// Image lower-left y in points.
    pub draw_y: f64,
    /// Decoded image width in pixels (after crop, if any).
    pub image_width: u32,
    /// Decoded image height in pixels (after crop, if any).
    pub image_height: u32,
}

/// The in-memory result of an image-to-PDF build.
#[derive(Debug, Clone)]
pub struct BuiltImagePdf {
    /// The built PDF bytes, verified by the engine.
    pub bytes: Vec<u8>,
    /// Per-page placement facts.
    pub placements: Vec<PagePlacement>,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
}

/// Frontend-provided OCR step.
///
/// Implementations run the real local OCR pipeline on the built image-only
/// PDF and return the searchable PDF bytes. The conversion domain never
/// depends on the OCR crate or a frontend: a CLI/GUI supplies this object.
pub trait OcrAssistant {
    /// Add a searchable text layer to `pdf_bytes`.
    ///
    /// # Errors
    /// A typed runtime error (usage when the helper is missing, internal when
    /// the returned document cannot be verified).
    fn add_searchable_layer(
        &self,
        pdf_bytes: &[u8],
        request: &OcrRequest,
        deterministic: bool,
    ) -> Result<OcrRun>;

    /// Variant that receives the Create observer so long OCR runs can be
    /// cancelled and report progress. Assistants without a native bridge use
    /// the plain method.
    ///
    /// # Errors
    /// Propagates the plain method's errors by default.
    fn add_searchable_layer_with_progress(
        &self,
        pdf_bytes: &[u8],
        request: &OcrRequest,
        deterministic: bool,
        observer: &mut dyn ConversionObserver,
    ) -> Result<OcrRun> {
        let _ = observer;
        self.add_searchable_layer(pdf_bytes, request, deterministic)
    }
}

/// Result of one OCR-assisted build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrRun {
    /// Searchable PDF bytes.
    pub pdf_bytes: Vec<u8>,
    /// Number of words added (informational).
    pub words: usize,
    /// Helper version line (informational).
    pub helper_version: String,
}

/// Marker used when no OCR assistant is supplied.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoOcr;

/// Progress and cancellation sink for a Create job.
pub trait ConversionObserver {
    /// Report `done` of `total` work units at a named stage.
    fn progress(&mut self, done: u32, total: u32, stage: &str);
    /// Whether the caller asked the job to stop.
    fn is_cancelled(&self) -> bool;
}

/// Observer for synchronous callers that need no progress.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopConversionObserver;

impl ConversionObserver for NoopConversionObserver {
    fn progress(&mut self, _done: u32, _total: u32, _stage: &str) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Explicit decode/accumulation limits, used by tests to prove bounds are
/// enforced before expensive work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum pages.
    pub max_pages: u32,
    /// Maximum summed pixels across all pages.
    pub max_total_pixels: u64,
    /// Maximum pixels in one image.
    pub max_image_pixels: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pages: MAX_PAGES,
            max_total_pixels: MAX_TOTAL_PIXELS,
            max_image_pixels: MAX_IMAGE_PIXELS,
        }
    }
}

/// Build an image PDF with a custom observer.
///
/// # Errors
/// Same categories as [`build_document`], plus cancellation (exit 8) when the
/// observer asks the job to stop.
pub fn build_document_with(
    task: &Image2PdfTask,
    context: &OperationContext,
    ocr: Option<&dyn OcrAssistant>,
    observer: &mut dyn ConversionObserver,
) -> Result<BuiltImagePdf> {
    build_document_with_limits(task, context, ocr, observer, &Limits::default())
}

/// Count pages an image file will contribute (multi-page TIFF aware).
///
/// Reads container metadata only; no pixels are decoded. Used by previews so
/// a multi-page TIFF is not reported as a single page.
///
/// # Errors
/// Input-unavailable or unsupported error for a missing/invalid image.
pub fn image_page_count(path: &Path) -> Result<u32> {
    if !path.is_file() {
        return Err(MpdfuError::input_unavailable(
            path,
            "the image file does not exist or is not a regular file",
        ));
    }
    let extension_is_tiff = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "tif" | "tiff"));
    let mut file = std::fs::File::open(path).map_err(|err| MpdfuError::input_io(path, &err))?;
    let mut signature = [0_u8; 4];
    let signature_is_tiff = std::io::Read::read_exact(&mut file, &mut signature).is_ok()
        && matches!(signature, [b'I', b'I', 42, 0] | [b'M', b'M', 0, 42]);
    if !extension_is_tiff && !signature_is_tiff {
        return Ok(1);
    }
    let mut decoder = tiff::decoder::Decoder::new(
        std::fs::File::open(path).map_err(|err| MpdfuError::input_io(path, &err))?,
    )
    .map_err(|err| MpdfuError::unsupported(format!("TIFF decode failed: {err}")))?;
    let mut count = 0_u32;
    loop {
        let (width, height) = decoder
            .dimensions()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF dimensions failed: {err}")))?;
        check_dimensions_with(width, height, MAX_IMAGE_PIXELS)?;
        if count == MAX_PAGES {
            return Err(MpdfuError::unsupported(format!(
                "TIFF page count exceeds the {MAX_PAGES}-page limit"
            )));
        }
        count = count.saturating_add(1);
        if !decoder.more_images() {
            break;
        }
        decoder
            .next_image()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF next page failed: {err}")))?;
    }
    Ok(count)
}

/// Build an image PDF, optionally handing it to an OCR assistant.
///
/// # Errors
/// Typed runtime errors for missing/corrupt images, oversized or unsupported
/// inputs, invalid layout, OCR helper failures, and verification failures.
#[allow(
    clippy::too_many_lines,
    clippy::single_match_else,
    reason = "decode, place, build, verify and OCR form one linear pipeline"
)]
pub fn build_document(
    task: &Image2PdfTask,
    context: &OperationContext,
    ocr: Option<&dyn OcrAssistant>,
) -> Result<BuiltImagePdf> {
    build_document_with_limits(
        task,
        context,
        ocr,
        &mut NoopConversionObserver,
        &Limits::default(),
    )
}

/// Core builder with explicit limits and a live observer.
///
/// # Errors
/// Typed runtime errors for invalid inputs, bound violations, cancellation,
/// OCR failures, and verification failures.
#[allow(
    clippy::too_many_lines,
    clippy::single_match_else,
    reason = "decode, place, build, verify and OCR form one linear pipeline"
)]
pub fn build_document_with_limits(
    task: &Image2PdfTask,
    context: &OperationContext,
    ocr: Option<&dyn OcrAssistant>,
    observer: &mut dyn ConversionObserver,
    limits: &Limits,
) -> Result<BuiltImagePdf> {
    task.validate()?;
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("image2pdf"));
    }
    let mut warnings = Vec::new();
    let mut ordered: Vec<PathBuf> = task.inputs.clone();
    if task.layout.order == OrderMode::FileName {
        ordered.sort_by(|a, b| {
            let a_name = a
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let b_name = b
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            a_name.cmp(&b_name).then_with(|| a.cmp(b))
        });
    }

    let mut decoded: Vec<DecodedImage> = Vec::with_capacity(ordered.len());
    let mut total_pixels = 0_u64;
    let total_inputs = u32::try_from(ordered.len()).unwrap_or(u32::MAX);
    for (index, path) in ordered.iter().enumerate() {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("image2pdf"));
        }
        observer.progress(
            u32::try_from(index).unwrap_or(u32::MAX),
            total_inputs,
            "decoding image",
        );
        let remaining_pages = limits
            .max_pages
            .saturating_sub(u32::try_from(decoded.len()).unwrap_or(u32::MAX));
        let remaining_pixels = limits.max_total_pixels.saturating_sub(total_pixels);
        let pages = decode_image_with_limits(path, limits, remaining_pages, remaining_pixels)?;
        for page in pages {
            let pixels = page.pixels();
            total_pixels = total_pixels.saturating_add(pixels);
            if total_pixels > limits.max_total_pixels {
                return Err(MpdfuError::unsupported(
                    "the combined images exceed the total pixel limit",
                ));
            }
            decoded.push(page);
        }
    }
    if decoded.len() > usize::try_from(limits.max_pages).unwrap_or(usize::MAX) {
        return Err(MpdfuError::unsupported(format!(
            "the images produce more than {} pages",
            limits.max_pages
        )));
    }

    let (page_w, page_h) = task.layout.orientation.applied_to(
        task.layout.page.portrait_points().0,
        task.layout.page.portrait_points().1,
    );
    let margin = task.layout.margin_points;
    let half = page_w.min(page_h) / 2.0;
    if margin >= half {
        return Err(MpdfuError::usage("the margin leaves no usable page area"));
    }
    let content_w = page_w - 2.0 * margin;
    let content_h = page_h - 2.0 * margin;

    let mut placements = Vec::with_capacity(decoded.len());
    let mut built_pages = Vec::with_capacity(decoded.len());
    let total_pages = u32::try_from(decoded.len()).unwrap_or(u32::MAX);
    for (index, image) in decoded.iter().enumerate() {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("image2pdf"));
        }
        observer.progress(
            u32::try_from(index).unwrap_or(u32::MAX),
            total_pages,
            "placing page",
        );
        let page_number = u32::try_from(index).unwrap_or(u32::MAX);
        let crop = task.layout.fit == FitMode::CropToContent;
        let (rgba, width, height) = if crop {
            match crop_to_content(&image.rgba, image.width, image.height) {
                Some((buffer, w, h)) => (buffer, w, h),
                None => {
                    warnings.push(format!(
                        "page {} had no visible content; the full image was kept",
                        page_number + 1
                    ));
                    (image.rgba.clone(), image.width, image.height)
                }
            }
        } else {
            (image.rgba.clone(), image.width, image.height)
        };
        let image_w = f64::from(width);
        let image_h = f64::from(height);
        let scale = match task.layout.fit {
            FitMode::FitToPage | FitMode::CropToContent => {
                (content_w / image_w).min(content_h / image_h)
            }
            FitMode::ActualSize => 72.0 / task.layout.actual_dpi,
        };
        if !scale.is_finite() || scale <= 0.0 {
            return Err(MpdfuError::unsupported(format!(
                "page {} has unusable image dimensions",
                page_number + 1
            )));
        }
        let draw_w = image_w * scale;
        let draw_h = image_h * scale;
        let draw_x = (page_w - draw_w) / 2.0;
        let draw_y = (page_h - draw_h) / 2.0;
        if draw_w > page_w + 0.5 || draw_h > page_h + 0.5 {
            warnings.push(format!(
                "page {} extends past the sheet at native size and was clipped",
                page_number + 1
            ));
        }
        placements.push(PagePlacement {
            page: page_number + 1,
            source: image.source.display().to_string(),
            page_width: page_w,
            page_height: page_h,
            draw_width: draw_w,
            draw_height: draw_h,
            draw_x,
            draw_y,
            image_width: width,
            image_height: height,
        });
        built_pages.push(BuiltPage {
            page_width: page_w,
            page_height: page_h,
            draw_x,
            draw_y,
            draw_width: draw_w,
            draw_height: draw_h,
            rgba,
            image_width: width,
            image_height: height,
        });
    }

    let bytes = build_pdf(&built_pages, context.deterministic_timestamp());
    let page_count = u32::try_from(built_pages.len()).unwrap_or(u32::MAX);
    verify_generated(&bytes, page_count, page_w, page_h)?;

    let mut final_bytes = bytes;
    let mut ocr_words = 0_usize;
    let mut ocr_version = String::new();
    if task.ocr.is_some() {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("image2pdf"));
        }
        observer.progress(0, 1, "local OCR");
        let assistant = ocr.ok_or_else(|| {
            MpdfuError::internal("an OCR request was present but no OCR assistant was supplied")
        })?;
        let request = task
            .ocr
            .as_ref()
            .ok_or_else(|| MpdfuError::internal("missing OCR request"))?;
        let run = assistant.add_searchable_layer_with_progress(
            &final_bytes,
            request,
            context.deterministic,
            observer,
        )?;
        verify_generated(&run.pdf_bytes, page_count, page_w, page_h)?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("image2pdf"));
        }
        final_bytes = run.pdf_bytes;
        ocr_words = run.words;
        ocr_version = run.helper_version;
        observer.progress(1, 1, "local OCR done");
    }
    if !ocr_version.is_empty() {
        warnings.push(format!(
            "OCR helper: {ocr_version}; words added: {ocr_words}"
        ));
    }

    Ok(BuiltImagePdf {
        bytes: final_bytes,
        placements,
        warnings,
    })
}

fn decode_image_with_limits(
    path: &Path,
    limits: &Limits,
    max_pages: u32,
    max_pixels: u64,
) -> Result<Vec<DecodedImage>> {
    if !path.is_file() {
        return Err(MpdfuError::input_unavailable(
            path,
            "the image file does not exist or is not a regular file",
        ));
    }
    let bytes = std::fs::read(path).map_err(|err| MpdfuError::input_io(path, &err))?;
    let is_tiff = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "tif" | "tiff"))
        || image::guess_format(&bytes)
            .is_ok_and(|format| matches!(format, image::ImageFormat::Tiff));
    if is_tiff {
        return decode_tiff_with_limits(path, &bytes, limits, max_pages, max_pixels);
    }
    let allowed = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "bmp" | "webp"
            )
        })
        || image::guess_format(&bytes).is_ok_and(|format| {
            matches!(
                format,
                image::ImageFormat::Png
                    | image::ImageFormat::Jpeg
                    | image::ImageFormat::Bmp
                    | image::ImageFormat::WebP
            )
        });
    if !allowed {
        return Err(MpdfuError::unsupported(format!(
            "image '{}' is not a supported format; use PNG, JPEG, TIFF, BMP or WebP",
            path.display()
        )));
    }
    // Inspect header dimensions with a throwaway decoder so the decoder used
    // for the real decode still sees the EXIF blocks needed for orientation.
    let header_decoder = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|err| MpdfuError::unsupported(format!("cannot identify image: {err}")))?
        .into_decoder()
        .map_err(|err| MpdfuError::unsupported(format!("the image could not be decoded: {err}")))?;
    let (width, height) = header_decoder.dimensions();
    check_dimensions_with(width, height, limits.max_image_pixels)?;
    drop(header_decoder);

    let mut decoder = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|err| MpdfuError::unsupported(format!("cannot identify image: {err}")))?
        .into_decoder()
        .map_err(|err| MpdfuError::unsupported(format!("the image could not be decoded: {err}")))?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > max_pixels {
        return Err(MpdfuError::unsupported(
            "the combined images exceed the total pixel limit",
        ));
    }
    if max_pages == 0 {
        return Err(MpdfuError::unsupported(
            "the images produce more pages than the page limit",
        ));
    }
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|err| MpdfuError::unsupported(format!("the image could not be decoded: {err}")))?;
    image.apply_orientation(orientation);
    let (out_width, out_height) = image.dimensions();
    let rgba = image.to_rgba8().into_raw();
    Ok(vec![DecodedImage {
        source: path.to_path_buf(),
        rgba,
        width: out_width,
        height: out_height,
    }])
}

fn decode_tiff_with_limits(
    path: &Path,
    bytes: &[u8],
    limits: &Limits,
    max_pages: u32,
    max_pixels: u64,
) -> Result<Vec<DecodedImage>> {
    // First pass: inspect IFD metadata only, before decoding any page.
    let mut inspector = tiff::decoder::Decoder::new(Cursor::new(bytes))
        .map_err(|err| MpdfuError::unsupported(format!("TIFF decode failed: {err}")))?;
    let mut budget = max_pixels;
    let mut count = 0_u32;
    loop {
        let (width, height) = inspector
            .dimensions()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF dimensions failed: {err}")))?;
        check_dimensions_with(width, height, limits.max_image_pixels)?;
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        if pixels > budget {
            return Err(MpdfuError::unsupported(
                "the combined images exceed the total pixel limit",
            ));
        }
        budget -= pixels;
        count = count.saturating_add(1);
        if count > max_pages {
            return Err(MpdfuError::unsupported(
                "the TIFF has more pages than the page limit",
            ));
        }
        if !inspector.more_images() {
            break;
        }
        inspector
            .next_image()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF next page failed: {err}")))?;
    }
    drop(inspector);

    // Second pass: decode pages now that the bounds are known to be safe.
    let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes))
        .map_err(|err| MpdfuError::unsupported(format!("TIFF decode failed: {err}")))?;
    let mut pages = Vec::with_capacity(usize::try_from(count).unwrap_or(usize::MAX));
    for _ in 0..count {
        let (width, height) = decoder
            .dimensions()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF dimensions failed: {err}")))?;
        let color = decoder
            .colortype()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF color type failed: {err}")))?;
        let orientation = decoder
            .find_tag_unsigned::<u16>(tiff::tags::Tag::Orientation)
            .unwrap_or(None)
            .unwrap_or(1);
        let result = decoder
            .read_image()
            .map_err(|err| MpdfuError::unsupported(format!("TIFF page decode failed: {err}")))?;
        let mut dynamic = tiff_to_image(result, color, width, height)?;
        let orientation = match orientation {
            2 => image::metadata::Orientation::FlipHorizontal,
            3 => image::metadata::Orientation::Rotate180,
            4 => image::metadata::Orientation::FlipVertical,
            5 => image::metadata::Orientation::Rotate90FlipH,
            6 => image::metadata::Orientation::Rotate90,
            7 => image::metadata::Orientation::Rotate270FlipH,
            8 => image::metadata::Orientation::Rotate270,
            _ => image::metadata::Orientation::NoTransforms,
        };
        dynamic.apply_orientation(orientation);
        let (out_w, out_h) = dynamic.dimensions();
        pages.push(DecodedImage {
            source: path.to_path_buf(),
            rgba: dynamic.to_rgba8().into_raw(),
            width: out_w,
            height: out_h,
        });
        if decoder.more_images() {
            decoder
                .next_image()
                .map_err(|err| MpdfuError::unsupported(format!("TIFF next page failed: {err}")))?;
        }
    }
    Ok(pages)
}

fn tiff_to_image(
    result: tiff::decoder::DecodingResult,
    color: tiff::ColorType,
    width: u32,
    height: u32,
) -> Result<DynamicImage> {
    let tiff::decoder::DecodingResult::U8(samples) = result else {
        return Err(MpdfuError::unsupported(
            "TIFF pages must use 8-bit samples; higher bit depths are not supported",
        ));
    };
    let image = match color {
        TiffColorType::Gray(8) => {
            image::GrayImage::from_raw(width, height, samples).map(DynamicImage::ImageLuma8)
        }
        TiffColorType::RGB(8) => {
            image::RgbImage::from_raw(width, height, samples).map(DynamicImage::ImageRgb8)
        }
        TiffColorType::RGBA(8) => {
            image::RgbaImage::from_raw(width, height, samples).map(DynamicImage::ImageRgba8)
        }
        TiffColorType::GrayA(8) => {
            image::GrayAlphaImage::from_raw(width, height, samples).map(DynamicImage::ImageLumaA8)
        }
        other => {
            return Err(MpdfuError::unsupported(format!(
                "TIFF color type {other:?} is not supported; use grayscale or RGB"
            )));
        }
    };
    image.ok_or_else(|| MpdfuError::unsupported("the TIFF page has an invalid pixel count"))
}

fn check_dimensions_with(width: u32, height: u32, max_pixels: u64) -> Result<()> {
    if width == 0 || height == 0 || u64::from(width).saturating_mul(u64::from(height)) > max_pixels
    {
        return Err(MpdfuError::unsupported(
            "the image has invalid dimensions or exceeds the pixel limit",
        ));
    }
    Ok(())
}

#[allow(
    clippy::many_single_char_names,
    reason = "image bounds use conventional x/y/w/h names"
)]
fn crop_to_content(rgba: &[u8], width: u32, height: u32) -> Option<(Vec<u8>, u32, u32)> {
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    if w == 0 || h == 0 || rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return None;
    }
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    for y in 0..h {
        for x in 0..w {
            let offset = (y * w + x) * 4;
            let r = i32::from(rgba[offset]);
            let g = i32::from(rgba[offset + 1]);
            let b = i32::from(rgba[offset + 2]);
            let a = i32::from(rgba[offset + 3]);
            let visible = a > 8
                && (255 - r > CROP_WHITE_THRESHOLD
                    || 255 - g > CROP_WHITE_THRESHOLD
                    || 255 - b > CROP_WHITE_THRESHOLD);
            if visible {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if max_x <= min_x || max_y <= min_y {
        return None;
    }
    let crop_w = max_x - min_x;
    let crop_h = max_y - min_y;
    let mut out = Vec::with_capacity(crop_w.saturating_mul(crop_h).saturating_mul(4));
    for y in min_y..max_y {
        let start = (y * w + min_x) * 4;
        let end = (y * w + max_x) * 4;
        if end <= rgba.len() {
            out.extend_from_slice(&rgba[start..end]);
        }
    }
    let out_w = u32::try_from(crop_w).ok()?;
    let out_h = u32::try_from(crop_h).ok()?;
    Some((out, out_w, out_h))
}

// ---------------------------------------------------------------------------
// PDF construction
// ---------------------------------------------------------------------------

struct BuiltPage {
    page_width: f64,
    page_height: f64,
    draw_x: f64,
    draw_y: f64,
    draw_width: f64,
    draw_height: f64,
    rgba: Vec<u8>,
    image_width: u32,
    image_height: u32,
}

fn fmt_num(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let formatted = format!("{value:.3}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1_u32;
    let mut b = 0_u32;
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn zlib_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut chunks = data.chunks(65_535).peekable();
    if chunks.peek().is_none() {
        out.push(1);
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&(!0_u16).to_le_bytes());
    } else {
        while let Some(chunk) = chunks.next() {
            let last = u8::from(chunks.peek().is_none());
            let len = u16::try_from(chunk.len()).unwrap_or(u16::MAX);
            out.push(last);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn rgb_stream(rgba: &[u8]) -> Vec<u8> {
    let pixels = rgba.len() / 4;
    let mut raw = Vec::with_capacity(pixels.saturating_mul(3));
    for chunk in rgba.chunks_exact(4) {
        let a = u32::from(chunk[3]);
        for channel in [0_usize, 1, 2] {
            let color = u32::from(chunk[channel]);
            let composited = (color * a + 255 * (255 - a) + 127) / 255;
            raw.push(u8::try_from(composited).unwrap_or(255));
        }
    }
    zlib_store(&raw)
}

fn stream_object(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

fn build_pdf(pages: &[BuiltPage], timestamp: Option<&str>) -> Vec<u8> {
    // Object order: 1 catalog, 2 pages, 3 info, then per page:
    // content, image, page. Reserved slots keep the layout deterministic.
    let mut objects: Vec<Vec<u8>> = vec![Vec::new(), Vec::new(), Vec::new()];
    let mut page_ids = Vec::with_capacity(pages.len());
    for page in pages {
        let content = format!(
            "q 0 0 {} {} re W n q {} 0 0 {} {} {} cm /Im0 Do Q Q\n",
            fmt_num(page.page_width),
            fmt_num(page.page_height),
            fmt_num(page.draw_width),
            fmt_num(page.draw_height),
            fmt_num(page.draw_x),
            fmt_num(page.draw_y),
        );
        let content_id = objects.len() + 1;
        objects.push(stream_object("", content.as_bytes()));
        let image_id = objects.len() + 1;
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            page.image_width, page.image_height
        );
        objects.push(stream_object(&dict, &rgb_stream(&page.rgba)));
        let page_id = objects.len() + 1;
        page_ids.push(page_id);
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>",
                fmt_num(page.page_width),
                fmt_num(page.page_height)
            )
            .into_bytes(),
        );
    }
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    )
    .into_bytes();
    let mut info = String::from("<< /Producer (my-pdf-utils image-to-PDF) /Creator (my-pdf-utils)");
    if let Some(timestamp) = timestamp {
        let _ = write!(info, " /CreationDate ({timestamp}) /ModDate ({timestamp})");
    }
    info.push_str(" >>");
    objects[2] = info.into_bytes();

    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = writeln!(out, "{} 0 obj", index + 1);
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_start = out.len();
    let size = objects.len() + 1;
    let _ = writeln!(out, "xref\n0 {size}\n0000000000 65535 f ");
    for offset in &offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {size} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_start}\n%%EOF\n"
    );
    out
}

fn verify_generated(
    bytes: &[u8],
    expected_pages: u32,
    expected_width: f64,
    expected_height: f64,
) -> Result<()> {
    let document = Document::open_from_bytes(bytes, None)
        .map_err(|err| MpdfuError::internal(format!("generated PDF failed verification: {err}")))?;
    if document.page_count() != expected_pages {
        return Err(MpdfuError::internal(format!(
            "generated PDF has {} page(s), expected {expected_pages}",
            document.page_count()
        )));
    }
    let info = document.inspect();
    for page in info.pages {
        if (page.width_points - expected_width).abs() > 0.5
            || (page.height_points - expected_height).abs() > 0.5
        {
            return Err(MpdfuError::internal(format!(
                "generated page {} has unexpected geometry",
                page.page_number
            )));
        }
    }
    Ok(())
}

/// Outcome data for the `image2pdf` verb, shared by text and JSON modes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Image2PdfOutcome {
    /// Inputs actually used, in page order.
    pub inputs: Vec<String>,
    /// Output path (or planned path in dry-run mode).
    pub output: String,
    /// Pages written.
    pub pages: u32,
    /// Page size name.
    pub page_size: String,
    /// Orientation name.
    pub orientation: String,
    /// Fit mode name.
    pub fit: String,
    /// Ordering name.
    pub order: String,
    /// Per-page geometry.
    pub placements: Vec<PagePlacement>,
    /// Whether OCR was enabled.
    pub ocr: bool,
    /// Words added by OCR (zero when disabled).
    pub ocr_words: usize,
    /// Non-fatal warnings.
    pub warnings: Vec<String>,
}

impl Image2PdfOutcome {
    /// Convert to the JSON `data` value embedded in the CLI envelope.
    #[must_use]
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// Editable image-to-PDF settings shared by the CLI parser and GUI form.
///
/// All fields are strings/numbers so a headless form can be serialised and
/// compared with the flags the CLI parser produces.
#[derive(Debug, Clone, PartialEq)]
pub struct Image2PdfForm {
    /// Newline-separated image paths.
    pub images: String,
    /// Page size text (`a4`, `letter`, or an explicit size).
    pub page_size: String,
    /// Orientation text.
    pub orientation: String,
    /// Margin text in points.
    pub margin: String,
    /// Fit-mode text.
    pub fit: String,
    /// Actual-size DPI text.
    pub actual_dpi: String,
    /// Ordering text.
    pub order: String,
    /// Enable OCR.
    pub ocr: bool,
    /// OCR language codes.
    pub ocr_lang: String,
    /// Explicit OCR helper path.
    pub ocr_helper: String,
    /// Explicit OCR tessdata directory.
    pub ocr_tessdata: String,
    /// OCR DPI.
    pub ocr_dpi: u32,
    /// Explicit output path.
    pub out: String,
    /// Output directory override.
    pub out_dir: String,
    /// Allow overwrite.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
}

impl Default for Image2PdfForm {
    fn default() -> Self {
        Self {
            images: String::new(),
            page_size: "a4".to_owned(),
            orientation: "portrait".to_owned(),
            margin: "36".to_owned(),
            fit: "fit".to_owned(),
            actual_dpi: "300".to_owned(),
            order: "name".to_owned(),
            ocr: false,
            ocr_lang: "eng".to_owned(),
            ocr_helper: String::new(),
            ocr_tessdata: String::new(),
            ocr_dpi: 300,
            out: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
        }
    }
}

impl Image2PdfForm {
    /// Build the shared task from the form's values.
    ///
    /// # Errors
    /// Usage error for malformed numeric/text controls.
    pub fn build_task(&self) -> Result<Image2PdfTask> {
        let images: Vec<PathBuf> = self
            .images
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();
        let margin = self
            .margin
            .trim()
            .parse::<f64>()
            .map_err(|_| MpdfuError::usage("margin must be a number"))?;
        let actual_dpi = self
            .actual_dpi
            .trim()
            .parse::<f64>()
            .map_err(|_| MpdfuError::usage("actual-size DPI must be a number"))?;
        let layout = ImageLayout {
            page: PageSizeOption::parse(&self.page_size)?,
            orientation: PageOrientation::parse(&self.orientation)?,
            margin_points: margin,
            fit: FitMode::parse(&self.fit)?,
            actual_dpi,
            order: OrderMode::parse(&self.order)?,
        };
        let ocr = self.ocr.then(|| OcrRequest {
            languages: self.ocr_lang.clone(),
            helper: optional_path(&self.ocr_helper),
            tessdata: optional_path(&self.ocr_tessdata),
            dpi: self.ocr_dpi,
        });
        let mut task = Image2PdfTask::new(images);
        task.layout = layout;
        task.ocr = ocr;
        Ok(task)
    }

    /// Global operation context mirroring the form's checkboxes.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: optional_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            ..OperationContext::new()
        }
    }

    /// Equivalent CLI argv tokens for this form (used by equivalence tests).
    #[must_use]
    pub fn cli_args(&self) -> Vec<String> {
        let mut args: Vec<String> = self
            .images
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        args.extend([
            "--page-size".to_owned(),
            self.page_size.clone(),
            "--orientation".to_owned(),
            self.orientation.clone(),
            "--margin".to_owned(),
            self.margin.clone(),
            "--fit".to_owned(),
            self.fit.clone(),
            "--actual-dpi".to_owned(),
            self.actual_dpi.clone(),
            "--order".to_owned(),
            self.order.clone(),
        ]);
        if self.ocr {
            args.push("--ocr".to_owned());
            args.extend(["--ocr-lang".to_owned(), self.ocr_lang.clone()]);
            args.extend(["--ocr-dpi".to_owned(), self.ocr_dpi.to_string()]);
            if let Some(helper) = optional_path(&self.ocr_helper) {
                args.extend(["--ocr-helper".to_owned(), helper.display().to_string()]);
            }
            if let Some(tessdata) = optional_path(&self.ocr_tessdata) {
                args.extend(["--ocr-tessdata".to_owned(), tessdata.display().to_string()]);
            }
        }
        if let Some(out) = optional_path(&self.out) {
            args.extend(["--out".to_owned(), out.display().to_string()]);
        }
        args
    }
}

fn optional_path(text: &str) -> Option<PathBuf> {
    if text.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(text.trim()))
    }
}

/// Password helper kept for GUI parity with other domains.
#[must_use]
pub fn secret_from_text(text: &str) -> Option<Secret> {
    if text.is_empty() {
        None
    } else {
        Some(Secret::from_text(text))
    }
}
