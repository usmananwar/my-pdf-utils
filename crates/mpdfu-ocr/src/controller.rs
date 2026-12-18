//! Shared OCR task used by the CLI handler and the GUI screen.
//!
//! Both frontends build an [`OcrTask`] and call [`execute_task`], so a given
//! set of options always produces the same searchable-PDF structure. Long
//! work reports progress through [`ProgressObserver`] and is cooperatively
//! cancellable; a cancelled or failed task leaves no output and no temp files.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// Upper bound on concurrent helper invocations (reference class = 4 CPUs).
const MAX_OCR_WORKERS: usize = 4;

/// Cancellation-only view shared by OCR workers. Progress is reported by the
/// caller in deterministic page order after recognition completes.
struct SharedCancel<'a> {
    flag: &'a AtomicBool,
}

impl ProgressObserver for SharedCancel<'_> {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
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
    /// Largest orientation correction applied, in clockwise degrees
    /// (`0`, `90`, `180` or `270`).
    pub max_rotation_applied: i32,
}

/// Run one OCR task and return the frontend-neutral outcome.
///
/// # Errors
/// Any typed runtime error: usage (bad options, missing helper/data),
/// password/input errors from opening the document, output collision,
/// cancellation, or internal errors. No partial output is written on failure.
#[allow(
    clippy::too_many_lines,
    reason = "one OCR run keeps validation, staging, the page loop, and the outcome in one visible flow"
)]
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
    let document = open_input(engine, &task.input, context)?;
    let pages = task.options.pages.resolve(document.page_count());
    if pages.is_empty() {
        return Err(MpdfuError::usage(
            "the page range selected no pages in this document",
        ));
    }

    let helper = Helper::resolve_with_cancel(&task.options, Some(&|| observer.is_cancelled()))?;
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
        max_rotation_applied: 0,
    };

    // Recognition (render + helper invocation) dominates OCR time and is
    // independent per page, so run it on a bounded pool of worker threads.
    // Document mutation stays sequential and in page order below, preserving
    // byte-identical output. The main thread keeps polling the caller's cancel
    // flag while workers run, so acknowledgement is not blocked by a worker.
    let mut pending: Vec<(usize, u32)> = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        if document.page_has_text(*page)? {
            summary.pages_skipped = summary.pages_skipped.saturating_add(1);
            continue;
        }
        pending.push((index, *page));
    }
    let workers = pending.len().clamp(1, MAX_OCR_WORKERS);
    // Shared immutable inputs for recognition; the mutable document is
    // unwrapped before the sequential text-layer commit below.
    let document = Arc::new(document);
    let options = Arc::new(task.options.clone());
    let helper = Arc::new(helper);
    let queue = Arc::new(Mutex::new(VecDeque::from(pending)));
    let results: Arc<Mutex<Vec<Option<OcrPageResult>>>> =
        Arc::new(Mutex::new(vec![None; pages.len()]));
    let failure: Arc<Mutex<Option<MpdfuError>>> = Arc::new(Mutex::new(None));
    let cancel_flag = Arc::new(AtomicBool::new(false));

    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        let failure = Arc::clone(&failure);
        let cancel_flag = Arc::clone(&cancel_flag);
        let options = Arc::clone(&options);
        let helper = Arc::clone(&helper);
        let work_dir = work.dir().to_path_buf();
        let document = Arc::clone(&document);
        handles.push(std::thread::spawn(move || {
            loop {
                if cancel_flag.load(Ordering::Relaxed)
                    || failure.lock().map_or(true, |guard| guard.is_some())
                {
                    break;
                }
                let next = queue.lock().map(|mut guard| guard.pop_front());
                let Some((index, page)) = next.unwrap_or(None) else {
                    break;
                };
                let mut worker_cancel = SharedCancel { flag: &cancel_flag };
                match recognize_page(
                    &document,
                    page,
                    &options,
                    &helper,
                    &work_dir,
                    index,
                    &mut worker_cancel,
                ) {
                    Ok(result) => {
                        if let Ok(mut guard) = results.lock() {
                            guard[index] = Some(result);
                        }
                    }
                    Err(error) => {
                        if let Ok(mut guard) = failure.lock() {
                            *guard = Some(error);
                        }
                        break;
                    }
                }
            }
        }));
    }
    while handles.iter().any(|handle| !handle.is_finished()) {
        if observer.is_cancelled() {
            cancel_flag.store(true, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for handle in handles {
        let _ = handle.join();
    }
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("ocr"));
    }
    if let Ok(guard) = failure.lock() {
        if let Some(error) = guard.as_ref() {
            return Err(MpdfuError::internal(error.to_string()));
        }
    }

    let mut document = Arc::try_unwrap(document)
        .map_err(|_| MpdfuError::internal("OCR worker still held the document"))?;
    let recognised = results
        .lock()
        .map_err(|_| MpdfuError::internal("OCR worker results lock poisoned"))?;
    for (index, page) in pages.iter().enumerate() {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("ocr"));
        }
        observer.progress(
            u32::try_from(index).unwrap_or(u32::MAX),
            total,
            &format!("recognizing page {page}"),
        );
        let Some(page_result) = recognised[index].as_ref() else {
            // Pages that already had text were skipped before recognition.
            continue;
        };
        let page_info = document.page_info(*page)?;
        let placed = place_words(
            page_result,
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
        summary.max_rotation_applied = summary
            .max_rotation_applied
            .max(page_result.rotation_applied.abs());
        let added =
            document.add_searchable_text_layer(*page, &placed, page_info.rotation_degrees)?;
        summary.words = summary.words.saturating_sub(added.glyphs_replaced);
        summary.pages_ocr = summary.pages_ocr.saturating_add(1);
        observer.progress(
            u32::try_from(index + 1).unwrap_or(u32::MAX),
            total,
            &format!("page {page}: {} word(s)", placed.len()),
        );
    }
    drop(recognised);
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

/// Observer that reports one file's progress inside the whole-run range
/// `[index * 1000, (index + 1) * 1000)` so a multi-file run keeps one
/// monotonic progress bar.
struct ScaledObserver<'a> {
    inner: &'a mut dyn ProgressObserver,
    index: u32,
    files: u32,
}

impl ProgressObserver for ScaledObserver<'_> {
    fn progress(&mut self, done: u32, total: u32, message: &str) {
        let span = 1000_u32;
        let inner = if total > 0 {
            done.saturating_mul(span) / total
        } else {
            0
        };
        self.inner.progress(
            self.index.saturating_mul(span).saturating_add(inner),
            self.files.saturating_mul(span),
            message,
        );
    }

    fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

/// Run every task in order, continuing after a failed file, and combine the
/// outcomes into one frontend-neutral result. Cancellation stops the queue:
/// files already finished keep their outputs and the file in flight writes
/// nothing.
///
/// # Errors
/// Cancellation before anything finished, an error when nothing succeeded,
/// or any typed error from [`execute_task`] when a single task is run.
pub fn execute_task_list(
    tasks: &[OcrTask],
    context: &OperationContext,
    observer: &mut dyn ProgressObserver,
) -> Result<CommandOutcome> {
    let total = u32::try_from(tasks.len()).unwrap_or(u32::MAX);
    let mut outcomes: Vec<CommandOutcome> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut cancelled = false;
    for (index, task) in tasks.iter().enumerate() {
        if observer.is_cancelled() {
            cancelled = true;
            break;
        }
        let file = u32::try_from(index).unwrap_or(u32::MAX);
        observer.progress(
            file.saturating_mul(1000),
            total.saturating_mul(1000),
            &format!("file {} of {total}: {}", index + 1, task.input.display()),
        );
        let mut scaled = ScaledObserver {
            inner: &mut *observer,
            index: file,
            files: total,
        };
        match execute_task(task, context, &mut scaled) {
            Ok(outcome) => outcomes.push(outcome),
            Err(err) if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled => {
                cancelled = true;
                break;
            }
            Err(err) => failures.push(format!("{}: {err}", task.input.display())),
        }
    }
    if observer.is_cancelled() {
        cancelled = true;
    }
    combine_outcomes(outcomes, &failures, cancelled, tasks.len())
}

/// Fold per-file outcomes into one result: a single clean run is returned
/// unchanged (the common case), a mixed run reports how many files succeeded
/// and lists every failure as a warning, and nothing succeeded is a typed
/// error.
fn combine_outcomes(
    mut outcomes: Vec<CommandOutcome>,
    failures: &[String],
    cancelled: bool,
    total: usize,
) -> Result<CommandOutcome> {
    if outcomes.is_empty() && failures.is_empty() {
        return Err(MpdfuError::cancelled("ocr"));
    }
    if outcomes.is_empty() {
        return Err(MpdfuError::batch_partial_failure(failures.len(), total));
    }
    if failures.is_empty() && !cancelled && outcomes.len() == 1 {
        if let Some(single) = outcomes.pop() {
            return Ok(single);
        }
    }
    let field = |name: &str| -> u64 {
        outcomes
            .iter()
            .map(|outcome| {
                outcome
                    .data
                    .as_ref()
                    .and_then(|data| data[name].as_u64())
                    .unwrap_or(0)
            })
            .sum()
    };
    let words = field("words");
    let pages = field("pages_ocr");
    let skipped = field("pages_skipped");
    let succeeded = outcomes.len();
    let inputs: Vec<PathBuf> = outcomes
        .iter()
        .flat_map(|outcome| outcome.inputs.clone())
        .collect();
    let outputs: Vec<PathBuf> = outcomes
        .iter()
        .flat_map(|outcome| outcome.outputs.clone())
        .collect();
    let mut warnings: Vec<String> = outcomes
        .iter()
        .flat_map(|outcome| outcome.warnings.clone())
        .collect();
    warnings.sort();
    warnings.dedup();
    if !failures.is_empty() {
        warnings.push(format!(
            "{} of {total} file(s) failed: {}",
            failures.len(),
            failures.join("; ")
        ));
    }
    if cancelled {
        warnings.push(format!(
            "cancelled after {succeeded} of {total} file(s); outputs already written were kept"
        ));
    }
    let summary = format!("OCR: {succeeded} of {total} file(s), {words} word(s) added");
    let mut detail = summary.clone();
    for failure in failures {
        detail.push('\n');
        detail.push_str(failure);
    }
    let mut outcome = CommandOutcome::new(summary)
        .inputs(inputs)
        .outputs(outputs)
        .detail(detail)
        .data(json!({
            "files": succeeded,
            "files_failed": failures.len(),
            "words": words,
            "pages_ocr": pages,
            "pages_skipped": skipped,
        }));
    for warning in warnings {
        outcome = outcome.warning(warning);
    }
    Ok(outcome)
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
    cancel_observer: &mut dyn ProgressObserver,
) -> Result<OcrPageResult> {
    let rendered = document.render_page_at_dpi(page, f64::from(options.dpi))?;
    let image = image::RgbaImage::from_raw(
        rendered.width_px,
        rendered.height_px,
        rendered.rgba8.clone(),
    )
    .ok_or_else(|| MpdfuError::internal("the rendered page had an unexpected pixel buffer"))?;
    let mut current = image::DynamicImage::ImageRgba8(image);
    let (source_width, source_height) = current.dimensions();
    // The helper reads a file path, so stage the render once.
    let staged = path_for(work_dir, index, "source.png");
    current.save(&staged).map_err(|err| {
        MpdfuError::internal(format!("could not stage a rendered OCR page: {err}"))
    })?;

    // Orientation handling only runs when geometry changes are allowed:
    // `off` never touches the raster, so the observed geometry stays true.
    // The orientation data is still consulted read-only, and a sideways page
    // is skipped instead of being filled with words that cannot be read
    // upright (recognition would only produce junk on its side).
    let mut rotation = 0;
    if options.orientation.enabled() {
        rotation =
            helper.orientation_with_cancel(&staged, Some(&|| cancel_observer.is_cancelled()))?;
        if rotation != 0 {
            current = helper::rotate_orientation(&current, rotation);
            current.save(&staged).map_err(|err| {
                MpdfuError::internal(format!("could not stage a rotated OCR page: {err}"))
            })?;
        }
    } else if helper.orientation_with_cancel(&staged, Some(&|| cancel_observer.is_cancelled()))?
        != 0
    {
        return Ok(OcrPageResult {
            words: Vec::new(),
            width_px: source_width,
            height_px: source_height,
            observed_skew: 0.0,
            skew_degrees: 0.0,
            rotation_applied: 0,
        });
    }

    // Measured on the staged raster; measuring never modifies it.
    let observed = helper::estimate_image_skew(&current);
    let apply = options.orientation.enabled()
        && (options.orientation == crate::options::OrientationMode::On || observed.abs() >= 0.2);
    let mut correction = None;
    if apply && observed.abs() >= 0.01 {
        current = helper::deskew_image(&current, observed);
        current.save(&staged).map_err(|err| {
            MpdfuError::internal(format!("could not stage a deskewed OCR page: {err}"))
        })?;
        correction = Some(observed);
    }

    if cancel_observer.is_cancelled() {
        return Err(MpdfuError::cancelled("ocr"));
    }
    let mut words = helper.recognize_with_cancel(
        &staged,
        &options.languages,
        6,
        Some(&|| cancel_observer.is_cancelled()),
    )?;
    let (staged_width, staged_height) = current.dimensions();
    if let Some(angle) = correction {
        words = helper::undo_deskew_words(words, angle, staged_width, staged_height);
    }
    if rotation != 0 {
        words = helper::unrotate_words(words, rotation, staged_width, staged_height);
    }
    let residual = match correction {
        Some(_) => helper::estimate_image_skew(&current),
        None => observed,
    };
    Ok(OcrPageResult {
        words,
        width_px: source_width,
        height_px: source_height,
        observed_skew: observed,
        skew_degrees: residual,
        rotation_applied: rotation,
    })
}

fn path_for(dir: &Path, index: usize, name: &str) -> PathBuf {
    dir.join(format!("page-{index:03}-{name}"))
}

/// Map recognised word boxes onto the page for the invisible text layer.
///
/// # Coordinate transform
///
/// Two coordinate spaces are involved; the mapping below is the exact chain
/// the renderer performs, run in reverse:
///
/// 1. **Display raster** (what [`mpdfu_engine::Document::render_page_at_dpi`]
///    returns, and therefore what the helper recognises): pixels with the
///    origin at the top-left of the page *as displayed*, i.e. after the page
///    dictionary's `/Rotate` has been applied and after the visible box has
///    been clipped. Its point size is the effective displayed size
///    (`page.width_points` x `page.height_points`, already swapped for
///    `90`/`270`), so one axis of the scale is
///    `displayed_points / image_pixels`.
/// 2. **PDF user space**: absolute coordinates of the visible box
///    (`CropBox`, else `MediaBox`), y growing up, *before* `/Rotate`.
///
/// The word box supplies the baseline start as display pixels
/// (`left`, `top + 0.85 * height` — the same baseline convention as before,
/// 15 % above the box bottom). Scaling by (1) gives the baseline in display
/// points `(X, Y)` with `Y` measured from the top of the displayed page.
/// Undoing `/Rotate` — which the PDF specification defines as a **clockwise**
/// rotation of the page when displayed — into crop-local coordinates
/// (`x`, `y`, with `cw`/`ch` the visible box size) is:
///
/// ```text
/// rotate 0  : x = X,      y = ch - Y     rotate 90  : x = Y,      y = X
/// rotate 180: x = cw - X, y = Y          rotate 270 : x = cw - Y, y = ch - X
/// ```
///
/// and the anchor in user space is `(page_box.x1 + x, page_box.y1 + y)`, so
/// a non-zero `CropBox` origin is honoured. The engine then emits a
/// counter-rotated text matrix (see [`mpdfu_engine::layer_text_basis`]) so
/// the glyphs read horizontally in the displayed page. Font size and width
/// are lengths of the displayed word box and are therefore unchanged by the
/// rotation itself.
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
    let display_width = page.width_points;
    let display_height = page.height_points;
    if display_width <= 0.0
        || display_height <= 0.0
        || page_box.width() <= 0.0
        || page_box.height() <= 0.0
    {
        return Err(MpdfuError::unsupported(format!(
            "page {} has no usable page box",
            page.page_number
        )));
    }
    // Displayed points per raster pixel, per axis: the raster *is* the page
    // as displayed, so this absorbs both the DPI and any odd crop dimension.
    let scale_x = display_width / f64::from(image_width);
    let scale_y = display_height / f64::from(image_height);
    let crop_width = page_box.width();
    let crop_height = page_box.height();
    let rotation = mpdfu_engine::effective_display_rotation(page.rotation_degrees);
    let mut out = Vec::with_capacity(result.words.len());
    for word in &result.words {
        // Baseline start in display points, `Y` measured from the top.
        let baseline_pixel_y = f64::from(word.top) + f64::from(word.height) * 0.85;
        let display_x = f64::from(word.left) * scale_x;
        let display_y = baseline_pixel_y * scale_y;
        // Display point -> crop-local user space, undoing `/Rotate`.
        let (local_x, local_y) = match rotation {
            90 => (display_y, display_x),
            180 => (crop_width - display_x, display_y),
            270 => (crop_width - display_y, crop_height - display_x),
            _ => (display_x, crop_height - display_y),
        };
        let baseline_x = page_box.x1 + local_x;
        let baseline_y = page_box.y1 + local_y;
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
            "max_rotation_applied": 0,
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
    use super::{
        NoopObserver, OcrTask, ProgressObserver, TempWork, execute_task_list, place_words,
    };
    use crate::helper::{OcrPageResult, OcrWordBox};
    use crate::options::{OcrOptions, PageSelection};
    use mpdfu_engine::{PageBox, PageInfo};
    use mpdfu_runtime::OperationContext;
    use std::error::Error;
    use std::path::Path;

    #[test]
    fn task_carries_options_for_both_frontends() {
        let options = OcrOptions {
            pages: PageSelection::pages(vec![2, 4]),
            languages: vec!["eng".to_owned()],
            ..OcrOptions::default()
        };
        let task = OcrTask::new("scan.pdf", options.clone());
        assert_eq!(task.input, Path::new("scan.pdf"));
        assert_eq!(task.options.pages.resolve(9), vec![2, 4]);
        let mut observer = NoopObserver;
        assert!(!observer.is_cancelled());
        observer.progress(1, 2, "step");
    }

    /// The scratch workspace behind every OCR run removes itself, including
    /// when the run exits through cancellation or an error.
    #[test]
    fn temp_work_removes_its_directory_when_dropped() -> std::result::Result<(), Box<dyn Error>> {
        let work = TempWork::new("ocr-test")?;
        let dir = work.dir().to_path_buf();
        assert!(
            dir.is_dir(),
            "the scratch directory must exist while running"
        );
        drop(work);
        assert!(!dir.exists(), "the scratch directory must be removed");
        Ok(())
    }

    /// A multi-file run keeps going after a failed file and aggregates the
    /// successes plus a warning that names the failure.
    #[test]
    fn task_list_continues_after_a_failed_file() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut tasks = Vec::new();
        for name in ["first.pdf", "missing.pdf", "third.pdf"] {
            let path = dir.path().join(name);
            if name != "missing.pdf" {
                std::fs::write(&path, b"%PDF-fixture")?;
            }
            tasks.push(OcrTask::new(path, OcrOptions::default()));
        }
        let mut context = OperationContext::new();
        context.dry_run = true;
        let mut observer = NoopObserver;
        let outcome = execute_task_list(&tasks, &context, &mut observer)?;
        assert_eq!(
            outcome.outputs.len(),
            2,
            "the failed file must not stop the queue: {:?}",
            outcome.outputs
        );
        assert!(
            outcome.summary.contains("2 of 3 file(s)"),
            "{}",
            outcome.summary
        );
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.contains("1 of 3 file(s) failed")),
            "{:?}",
            outcome.warnings
        );
        Ok(())
    }

    /// Cancelling in the middle of a list stops the queue: finished files
    /// keep their outputs, the rest never start, and the warning says
    /// exactly what happened; cancelling before anything finished is a
    /// typed cancellation error.
    #[test]
    fn task_list_cancellation_stops_between_files() -> std::result::Result<(), Box<dyn Error>> {
        struct CancelAfter {
            calls: u32,
        }
        impl ProgressObserver for CancelAfter {
            fn progress(&mut self, _done: u32, _total: u32, _message: &str) {
                self.calls = self.calls.saturating_add(1);
            }
            fn is_cancelled(&self) -> bool {
                self.calls >= 2
            }
        }
        struct CancelImmediately;
        impl ProgressObserver for CancelImmediately {
            fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
            fn is_cancelled(&self) -> bool {
                true
            }
        }

        let dir = tempfile::tempdir()?;
        let mut tasks = Vec::new();
        for name in ["one.pdf", "two.pdf", "three.pdf"] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"%PDF-fixture")?;
            tasks.push(OcrTask::new(path, OcrOptions::default()));
        }
        let mut context = OperationContext::new();
        context.dry_run = true;
        let mut observer = CancelAfter { calls: 0 };
        let outcome = execute_task_list(&tasks, &context, &mut observer)?;
        assert!(
            outcome.summary.contains("2 of 3 file(s)"),
            "the queue must stop between files: {}",
            outcome.summary
        );
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.contains("cancelled after 2 of 3")),
            "{:?}",
            outcome.warnings
        );
        assert_eq!(outcome.outputs.len(), 2);

        let err = match execute_task_list(&tasks, &context, &mut CancelImmediately) {
            Ok(_) => return Err("an immediately cancelled run must not succeed".into()),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 8, "cancellation maps to exit 8: {err}");
        Ok(())
    }

    /// One rotation case: page rotation, raster size, word box and the
    /// hand-computed user-space anchor the box must map to.
    struct RotationCase {
        rotation: i32,
        image: (u32, u32),
        word: (u32, u32, u32, u32),
        anchor: (f64, f64),
    }

    /// A page whose visible box is 540 x 700 pt at a non-zero origin
    /// (`CropBox [40 60 580 760]` inside a 612 x 792 pt media box), with the
    /// effective displayed size swapped for a quarter turn like the renderer
    /// reports it.
    fn rotated_page(rotation: i32) -> PageInfo {
        let quarter_turn = rotation == 90 || rotation == 270;
        PageInfo {
            page_number: 1,
            media_box: Some(PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 612.0,
                y2: 792.0,
            }),
            crop_box: Some(PageBox {
                x1: 40.0,
                y1: 60.0,
                x2: 580.0,
                y2: 760.0,
            }),
            rotation_degrees: rotation,
            width_points: if quarter_turn { 700.0 } else { 540.0 },
            height_points: if quarter_turn { 540.0 } else { 700.0 },
            annotation_count: 0,
        }
    }

    fn rotation_cases() -> [RotationCase; 4] {
        [
            RotationCase {
                rotation: 0,
                image: (540, 700),
                word: (60, 540, 40, 20),
                anchor: (100.0, 203.0),
            },
            RotationCase {
                rotation: 90,
                image: (700, 540),
                word: (140, 60, 20, 40),
                anchor: (134.0, 200.0),
            },
            RotationCase {
                rotation: 180,
                image: (540, 700),
                word: (440, 140, 40, 20),
                anchor: (140.0, 217.0),
            },
            RotationCase {
                rotation: 270,
                image: (700, 540),
                word: (540, 440, 20, 40),
                anchor: (106.0, 220.0),
            },
        ]
    }

    fn single_word_result(
        (left, top, width, height): (u32, u32, u32, u32),
        (image_w, image_h): (u32, u32),
    ) -> OcrPageResult {
        OcrPageResult {
            words: vec![OcrWordBox {
                text: "word".to_owned(),
                left,
                top,
                width,
                height,
                confidence: 95.0,
                line: 0,
                block: 1,
                paragraph: 1,
            }],
            width_px: image_w,
            height_px: image_h,
            observed_skew: 0.0,
            skew_degrees: 0.0,
            rotation_applied: 0,
        }
    }

    /// A word box recognised on the displayed raster must land on the
    /// matching user-space anchor for every `/Rotate` value with a
    /// non-zero-origin `CropBox`. The expected anchors were computed by hand
    /// from the inverse transform documented on `place_words`.
    #[test]
    fn place_words_anchors_follow_page_rotation_and_crop_origin()
    -> std::result::Result<(), Box<dyn Error>> {
        for case in rotation_cases() {
            let RotationCase {
                rotation,
                image: (image_w, image_h),
                word: (left, top, width, height),
                anchor: expected,
            } = case;
            let page = rotated_page(rotation);
            let result = single_word_result((left, top, width, height), (image_w, image_h));
            let placed = place_words(&result, &page, image_w, image_h)?;
            assert_eq!(placed.len(), 1);
            let word = &placed[0];
            assert!(
                (word.baseline_x - expected.0).abs() < 0.01
                    && (word.baseline_y - expected.1).abs() < 0.01,
                "rotate {rotation}: anchor ({}, {}) pt, expected ({}, {}) pt",
                word.baseline_x,
                word.baseline_y,
                expected.0,
                expected.1
            );
            assert!(
                (word.font_size - f64::from(height) * 0.9).abs() < 0.01,
                "rotate {rotation}: font size {} for box height {height}",
                word.font_size
            );
            assert!(
                (word.width - f64::from(width)).abs() < 0.01,
                "rotate {rotation}: width {} for box width {width}",
                word.width
            );
        }
        Ok(())
    }

    /// Each anchor must map back onto the baseline the word box came from
    /// when pushed through an *independent* forward map: the crop-local
    /// point is rotated clockwise with the rotation matrix and shifted into
    /// the displayed box, i.e. a different derivation from the product's
    /// per-quadrant inverse table, so a swapped axis or flipped sign cannot
    /// pass in both directions.
    #[test]
    fn place_words_anchors_map_back_to_the_recognised_baseline()
    -> std::result::Result<(), Box<dyn Error>> {
        for case in rotation_cases() {
            let RotationCase {
                rotation,
                image: (image_w, image_h),
                word: (left, top, width, height),
                anchor,
            } = case;
            let page = rotated_page(rotation);
            let crop = page.crop_box.ok_or("the case needs a crop box")?;
            let result = single_word_result((left, top, width, height), (image_w, image_h));
            let placed = place_words(&result, &page, image_w, image_h)?;
            let word = placed.first().ok_or("no placed word")?;
            let (x, y) = (word.baseline_x - crop.x1, word.baseline_y - crop.y1);
            let (crop_w, crop_h) = (crop.width(), crop.height());
            let (sin, cos) = (f64::from(rotation).to_radians()).sin_cos();
            let (rotated_x, rotated_y) = (x * cos + y * sin, -x * sin + y * cos);
            let (shift_x, shift_y) = match rotation {
                90 => (0.0, crop_w),
                180 => (crop_w, crop_h),
                270 => (crop_h, 0.0),
                _ => (0.0, 0.0),
            };
            let raster_x = (rotated_x + shift_x) / page.width_points * f64::from(image_w);
            let raster_y = (page.height_points - (rotated_y + shift_y)) / page.height_points
                * f64::from(image_h);
            let expected_x = f64::from(left);
            let expected_y = f64::from(top) + f64::from(height) * 0.85;
            assert!(
                (raster_x - expected_x).abs() < 0.05 && (raster_y - expected_y).abs() < 0.05,
                "rotate {rotation}: anchor ({}, {}) maps back to ({raster_x:.2}, {raster_y:.2}) px, \
                 expected ({expected_x}, {expected_y}) px (hand anchor {}, {})",
                word.baseline_x,
                word.baseline_y,
                anchor.0,
                anchor.1
            );
        }
        Ok(())
    }

    /// Media-box-only pages (the shape every image-to-PDF input has) keep the
    /// original unrotated placement, and an empty result stays empty.
    #[test]
    fn place_words_keeps_media_box_pages_and_empty_results_working()
    -> std::result::Result<(), Box<dyn Error>> {
        let media = PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: 612.0,
            y2: 792.0,
        };
        let page = PageInfo {
            page_number: 1,
            media_box: Some(media),
            crop_box: None,
            rotation_degrees: 0,
            width_points: 612.0,
            height_points: 792.0,
            annotation_count: 0,
        };
        let mut result = OcrPageResult {
            words: Vec::new(),
            width_px: 612,
            height_px: 792,
            observed_skew: 0.0,
            skew_degrees: 0.0,
            rotation_applied: 0,
        };
        assert!(place_words(&result, &page, 612, 792)?.is_empty());
        result.words.push(OcrWordBox {
            text: "hi".to_owned(),
            left: 72,
            top: 72,
            width: 36,
            height: 18,
            confidence: 95.0,
            line: 0,
            block: 1,
            paragraph: 1,
        });
        let placed = place_words(&result, &page, 612, 792)?;
        assert_eq!(placed.len(), 1);
        // 1 px/pt: the baseline sits 15 % above the box bottom, i.e. at
        // y = 792 - (72 + 0.85 * 18) = 704.7 pt.
        assert!((placed[0].baseline_x - 72.0).abs() < 0.01);
        assert!((placed[0].baseline_y - 704.7).abs() < 0.01);
        Ok(())
    }
}
