//! Shared OCR task used by the CLI handler and the GUI screen.
//!
//! Both frontends build an [`OcrTask`] and call [`execute_task`], so a given
//! set of options always produces the same searchable-PDF structure. Long
//! work reports progress through [`ProgressObserver`] and is cooperatively
//! cancellable; a cancelled or failed task leaves no output and no temp files.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::GenericImageView;
use mpdfu_engine::{PdfEngine, SearchableWord};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::helper::{self, Helper, OcrPageResult};
use crate::options::OcrOptions;

/// One OCR job: an input and the options that affect the output.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrTask {
    /// Input PDF or raster image.
    pub input: PathBuf,
    /// Options shared with the CLI flags and GUI form.
    pub options: OcrOptions,
}

impl OcrTask {
    /// Build a task for `input`.
    #[must_use]
    pub fn new(input: impl Into<PathBuf>, options: OcrOptions) -> Self {
        Self {
            input: input.into(),
            options,
        }
    }
}

/// Editable OCR settings shared by the GUI form and equivalence tests.
///
/// The form is plain data (all strings) so it can be rendered headlessly and
/// serialised by tests. [`OcrForm::build_task`] applies the same parsing as
/// the CLI flags, which is the CLI/GUI equivalence seam.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrForm {
    /// Input path.
    pub input: String,
    /// Current document password (stored as a secret in the context).
    pub password: String,
    /// Page-range text.
    pub pages: String,
    /// Comma-separated language codes.
    pub languages: String,
    /// Rasterisation DPI.
    pub dpi: u32,
    /// Orientation/deskew mode.
    pub orientation: crate::options::OrientationMode,
    /// Explicit helper path (empty means auto-detect).
    pub helper: String,
    /// Explicit tessdata directory (empty means auto-detect).
    pub tessdata: String,
    /// Explicit output path (empty means the naming policy).
    pub out: String,
    /// Output directory override.
    pub out_dir: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only.
    pub dry_run: bool,
}

impl Default for OcrForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            password: String::new(),
            pages: String::new(),
            languages: "eng".to_owned(),
            dpi: 300,
            orientation: crate::options::OrientationMode::Auto,
            helper: String::new(),
            tessdata: String::new(),
            out: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
        }
    }
}

impl OcrForm {
    /// Build the shared task from the form's values.
    ///
    /// # Errors
    /// Usage error for an empty input or invalid range/language text.
    pub fn build_task(&self) -> Result<OcrTask> {
        if self.input.trim().is_empty() {
            return Err(MpdfuError::usage("an input file is required"));
        }
        let pages = if self.pages.trim().is_empty() {
            crate::options::PageSelection::all()
        } else {
            crate::options::parse_page_range(&self.pages)?
        };
        let languages: Vec<String> = self
            .languages
            .split(',')
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .map(str::to_owned)
            .collect();
        let optional = |text: &str| {
            if text.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(text.trim()))
            }
        };
        let options = OcrOptions {
            pages,
            languages,
            dpi: self.dpi,
            orientation: self.orientation,
            helper: optional(&self.helper),
            helper_sha256: None,
            tessdata: optional(&self.tessdata),
            config_dir: None,
            out: optional(&self.out),
        };
        options.validate()?;
        Ok(OcrTask::new(self.input.trim(), options))
    }

    /// Global operation context mirroring the form's checkboxes.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: if self.out_dir.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(self.out_dir.trim()))
            },
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            password: if self.password.is_empty() {
                None
            } else {
                Some(Secret::from_text(&self.password))
            },
            ..OperationContext::new()
        }
    }

    /// The equivalent CLI argv tokens for this form (used by tests).
    #[must_use]
    pub fn cli_args(&self) -> Vec<String> {
        let mut args = vec![self.input.clone()];
        if !self.pages.trim().is_empty() {
            args.extend(["--pages".to_owned(), self.pages.clone()]);
        }
        args.extend(["--lang".to_owned(), self.languages.clone()]);
        args.extend(["--dpi".to_owned(), self.dpi.to_string()]);
        args.extend([
            "--orientation".to_owned(),
            self.orientation.as_str().to_owned(),
        ]);
        if !self.helper.trim().is_empty() {
            args.extend(["--helper".to_owned(), self.helper.clone()]);
        }
        if !self.tessdata.trim().is_empty() {
            args.extend(["--tessdata".to_owned(), self.tessdata.clone()]);
        }
        if !self.out.trim().is_empty() {
            args.extend(["--out".to_owned(), self.out.clone()]);
        }
        args
    }
}

/// Progress sink supplied by a frontend.
pub trait ProgressObserver {
    /// Report `done` of `total` units plus a short status line.
    fn progress(&mut self, done: u32, total: u32, message: &str);
    /// Whether the frontend asked the task to stop.
    fn is_cancelled(&self) -> bool;
}

/// Observer for synchronous callers that do not need progress.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopObserver;

impl ProgressObserver for NoopObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Structured result of an OCR run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrSummary {
    /// Number of pages selected by the range.
    pub pages_selected: usize,
    /// Pages that received a text layer.
    pub pages_ocr: usize,
    /// Selected pages skipped because they already had text or no words.
    pub pages_skipped: usize,
    /// Number of words written across all pages.
    pub words: usize,
    /// Helper version line.
    pub helper_version: String,
    /// Orientation/deskew mode used.
    pub orientation: String,
    /// Local tessdata directory used.
    pub tessdata: String,
    /// Largest absolute skew measured before correction, in degrees.
    pub max_observed_skew: f64,
    /// Largest absolute residual skew after correction, in degrees.
    pub max_residual_skew: f64,
}

/// Run one OCR task and return the frontend-neutral outcome.
///
/// # Errors
/// Any typed runtime error: usage (bad options, missing helper/data),
/// password/input errors from opening the document, output collision,
/// cancellation, or internal errors. No partial output is written on failure.
pub fn execute_task(
    task: &OcrTask,
    context: &OperationContext,
    observer: &mut dyn ProgressObserver,
) -> Result<CommandOutcome> {
    task.options.validate()?;
    if !task.input.is_file() {
        return Err(MpdfuError::input_unavailable(
            &task.input,
            "the input file does not exist or is not a regular file",
        ));
    }
    let output = plan_output(&task.input, task.options.out.as_ref(), context)?;
    if context.dry_run {
        return Ok(outcome_for_plan(&task.input, &output, &task.options));
    }

    let engine = PdfEngine::new();
    let mut document = open_input(engine, &task.input, context)?;
    let pages = task.options.pages.resolve(document.page_count());
    if pages.is_empty() {
        return Err(MpdfuError::usage(
            "the page range selected no pages in this document",
        ));
    }

    let helper = Helper::resolve(&task.options)?;
    let work = TempWork::new("ocr")?;
    let total = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let mut summary = OcrSummary {
        pages_selected: pages.len(),
        pages_ocr: 0,
        pages_skipped: 0,
        words: 0,
        helper_version: helper.version().to_owned(),
        orientation: task.options.orientation.as_str().to_owned(),
        tessdata: helper.tessdata().display().to_string(),
        max_observed_skew: 0.0,
        max_residual_skew: 0.0,
    };

    for (index, page) in pages.iter().enumerate() {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("ocr"));
        }
        observer.progress(
            u32::try_from(index).unwrap_or(u32::MAX),
            total,
            &format!("recognizing page {page}"),
        );
        if document.page_has_text(*page)? {
            summary.pages_skipped = summary.pages_skipped.saturating_add(1);
            continue;
        }
        let page_result =
            recognize_page(&document, *page, &task.options, &helper, work.dir(), index)?;
        let page_info = document.page_info(*page)?;
        let placed = place_words(
            &page_result,
            &page_info,
            page_result.width_px,
            page_result.height_px,
        )?;
        if placed.is_empty() {
            summary.pages_skipped = summary.pages_skipped.saturating_add(1);
            continue;
        }
        summary.words = summary.words.saturating_add(placed.len());
        summary.max_observed_skew = summary
            .max_observed_skew
            .max(page_result.observed_skew.abs());
        summary.max_residual_skew = summary
            .max_residual_skew
            .max(page_result.skew_degrees.abs());
        let added = document.add_searchable_text_layer(*page, &placed)?;
        summary.words = summary.words.saturating_sub(added.glyphs_replaced);
        summary.pages_ocr = summary.pages_ocr.saturating_add(1);
        observer.progress(
            u32::try_from(index + 1).unwrap_or(u32::MAX),
            total,
            &format!("page {page}: {} word(s)", placed.len()),
        );
    }
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("ocr"));
    }

    let bytes = document.to_bytes()?;
    context.write_output(&output, &bytes)?;
    observer.progress(total, total, "OCR complete");

    let detail = format!(
        "OCR: {} page(s) processed, {} word(s) added, {} skipped\nhelper: {}\nlanguage data: {}",
        summary.pages_ocr,
        summary.words,
        summary.pages_skipped,
        summary.helper_version,
        summary.tessdata
    );
    Ok(CommandOutcome::new(format!(
        "added searchable text to {} page(s)",
        summary.pages_ocr
    ))
    .inputs(vec![task.input.clone()])
    .outputs(vec![output])
    .detail(detail)
    .data(serde_json::to_value(&summary).unwrap_or_else(|_| json!({})))
    .warning(
        "non-English languages are best-effort; handwriting and complex layouts are not guaranteed",
    ))
}

fn plan_output(
    input: &Path,
    explicit: Option<&PathBuf>,
    context: &OperationContext,
) -> Result<PathBuf> {
    match explicit {
        Some(path) => {
            context.ensure_output_not_input(input, path)?;
            context.ensure_output_writable(path)
        }
        None => context.plan_output(input, &mpdfu_runtime::naming::Operation::Ocr),
    }
}

fn open_input(
    engine: PdfEngine,
    input: &Path,
    context: &OperationContext,
) -> Result<mpdfu_engine::Document> {
    let extension = input
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "tif" | "tiff" | "bmp"
    ) {
        engine.image_to_document(input, 300.0)
    } else {
        engine.open(input, context.password_text().as_deref())
    }
}

fn recognize_page(
    document: &mpdfu_engine::Document,
    page: u32,
    options: &OcrOptions,
    helper: &Helper,
    work_dir: &Path,
    index: usize,
) -> Result<OcrPageResult> {
    let rendered = document.render_page_at_dpi(page, f64::from(options.dpi))?;
    let image = image::RgbaImage::from_raw(
        rendered.width_px,
        rendered.height_px,
        rendered.rgba8.clone(),
    )
    .ok_or_else(|| MpdfuError::internal("the rendered page had an unexpected pixel buffer"))?;
    let mut current = image::DynamicImage::ImageRgba8(image);
    // The helper reads a file path, so write the first render once.
    let source = path_for(work_dir, index, "source.png");
    current.save(&source).map_err(|err| {
        MpdfuError::internal(format!("could not stage a rendered OCR page: {err}"))
    })?;
    let rotation = helper.orientation(&source);
    if rotation != 0 {
        current = helper::rotate_orientation(&current, rotation);
    }
    let mut words = helper.recognize(&source, &options.languages, 6)?;
    let observed = helper::estimate_image_skew(&current);
    let mut skew = observed;
    let apply = options.orientation.enabled()
        && (options.orientation == crate::options::OrientationMode::On || skew.abs() >= 0.2);
    if apply && skew.abs() >= 0.01 {
        // `estimate_image_skew` already returns the correction angle using
        // the same sign convention as `deskew_image`.
        current = helper::deskew_image(&current, skew);
        let deskewed = path_for(work_dir, index, "deskewed.png");
        current.save(&deskewed).map_err(|err| {
            MpdfuError::internal(format!("could not stage a deskewed OCR page: {err}"))
        })?;
        words = helper.recognize(&deskewed, &options.languages, 6)?;
        skew = helper::estimate_image_skew(&current);
    }
    let (width_px, height_px) = current.dimensions();
    Ok(OcrPageResult {
        words,
        width_px,
        height_px,
        observed_skew: observed,
        skew_degrees: if apply { skew } else { observed },
        rotation_applied: rotation,
    })
}

fn path_for(dir: &Path, index: usize, name: &str) -> PathBuf {
    dir.join(format!("page-{index:03}-{name}"))
}

fn place_words(
    result: &OcrPageResult,
    page: &mpdfu_engine::PageInfo,
    image_width: u32,
    image_height: u32,
) -> Result<Vec<SearchableWord>> {
    if image_width == 0 || image_height == 0 {
        return Ok(Vec::new());
    }
    let page_box = page.crop_box.or(page.media_box).ok_or_else(|| {
        MpdfuError::unsupported(format!("page {} has no usable page box", page.page_number))
    })?;
    let scale_x = page_box.width() / f64::from(image_width);
    let scale_y = page_box.height() / f64::from(image_height);
    let mut out = Vec::with_capacity(result.words.len());
    for word in &result.words {
        let baseline_x = page_box.x1 + f64::from(word.left) * scale_x;
        let box_bottom = page_box.y2 - f64::from(word.top + word.height) * scale_y;
        let baseline_y = box_bottom + f64::from(word.height) * scale_y * 0.15;
        let font_size = (f64::from(word.height) * scale_y * 0.9).max(1.0);
        let width = (f64::from(word.width) * scale_x).max(0.1);
        out.push(SearchableWord::new(
            &word.text, baseline_x, baseline_y, font_size, width,
        )?);
    }
    Ok(out)
}

fn outcome_for_plan(input: &Path, output: &Path, options: &OcrOptions) -> CommandOutcome {
    CommandOutcome::new(format!("planned OCR output {}", output.display()))
        .inputs(vec![input.to_path_buf()])
        .outputs(vec![output.to_path_buf()])
        .detail("dry run: no OCR was performed and no files were written")
        .data(json!({
            "pages_selected": 0,
            "pages_ocr": 0,
            "pages_skipped": 0,
            "words": 0,
            "helper_version": "not started (dry run)",
            "orientation": options.orientation.as_str(),
            "tessdata": "",
            "max_observed_skew": 0.0,
            "max_residual_skew": 0.0,
            "dry_run": true,
            "planned_output": output.display().to_string(),
            "page_range": options.pages.as_text(),
            "languages": options.languages,
        }))
}

/// RAII temp workspace: every file is removed when this value drops.
struct TempWork {
    dir: PathBuf,
}

impl TempWork {
    fn new(label: &str) -> Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = mpdfu_runtime::config::temp_dir()
            .join(format!("mpdfu-{label}-{}-{sequence}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempWork {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::{NoopObserver, OcrTask, ProgressObserver};
    use crate::options::{OcrOptions, PageSelection};

    #[test]
    fn task_carries_options_for_both_frontends() {
        let options = OcrOptions {
            pages: PageSelection::pages(vec![2, 4]),
            languages: vec!["eng".to_owned()],
            ..OcrOptions::default()
        };
        let task = OcrTask::new("scan.pdf", options.clone());
        assert_eq!(task.input, std::path::Path::new("scan.pdf"));
        assert_eq!(task.options.pages.resolve(9), vec![2, 4]);
        let mut observer = NoopObserver;
        assert!(!observer.is_cancelled());
        observer.progress(1, 2, "step");
    }
}
