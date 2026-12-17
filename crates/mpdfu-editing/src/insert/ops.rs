//! Execution of Insert jobs on the shared engine.
//!
//! [`execute_job`] is the one implementation both frontends use: the CLI
//! parses its verbs into an [`InsertJob`] and the GUI form builds the same
//! value, so equivalent settings produce equivalent documents.
//!
//! Every document is opened through the engine, edited in memory, and saved
//! atomically to a planned output path; inputs are never written. A batch
//! continues past failed documents and ends with the runtime batch error
//! (exit 7) listing them. Progress and cancellation flow through
//! [`InsertObserver`]; cancellation returns the runtime cancelled error
//! (exit 8) before anything is written for the document in flight.

use std::path::{Path, PathBuf};

use mpdfu_engine::{
    AnnotationFlattenOptions, Document, FlattenOptions, ImageColorSpace, ImageOverlay,
    LinkAnnotation, LinkBorder, LinkHighlight, PageBox, PdfImage, StandardFont, TextOverlay,
    TextPlacement, TextPreset, estimated_text_width,
};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::command::DETERMINISTIC_PDF_TIMESTAMP;
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};
use serde_json::json;

use crate::insert::model::{
    FlattenSettings, HeaderFooterSettings, InsertEntryOutcome, InsertJob, InsertLinkSettings,
    InsertObserver, InsertOperation, InsertOutcome, InsertPagesSettings, InsertPosition,
    InsertTool, PageNumberSettings, TextAlignment, WatermarkSettings,
};
use crate::insert::range;
use crate::insert::text::{
    Clock, FixedClock, PlaceholderValues, SystemClock, expand_placeholders, page_number_text,
};
/// Margin (points) used by corner presets when an image has no explicit
/// rectangle.
const IMAGE_PRESET_MARGIN: f64 = 36.0;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn check_cancel(observer: &dyn InsertObserver) -> Result<()> {
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("insert operation"));
    }
    Ok(())
}

/// Run an Insert job with the system clock (or the fixed deterministic
/// clock when `--deterministic` is set).
///
/// # Errors
/// Usage errors for invalid settings, the runtime taxonomy for document
/// failures, the cancelled error (exit 8) when the observer stops the run,
/// and the batch error (exit 7) when some documents of a batch failed.
pub fn execute_job(
    job: &InsertJob,
    context: &OperationContext,
    observer: &mut dyn InsertObserver,
) -> Result<InsertOutcome> {
    if context.deterministic {
        let clock = FixedClock::deterministic();
        execute_job_with_clock(job, context, &clock, observer)
    } else {
        execute_job_with_clock(job, context, &SystemClock, observer)
    }
}

/// Run an Insert job with an explicit clock (tests and deterministic mode).
///
/// # Errors
/// Same as [`execute_job`].
pub fn execute_job_with_clock(
    job: &InsertJob,
    context: &OperationContext,
    clock: &dyn Clock,
    observer: &mut dyn InsertObserver,
) -> Result<InsertOutcome> {
    job.validate()?;
    let password = context.password_text();

    // Open shared resources once for the whole batch.
    let source_document = match &job.operation {
        InsertOperation::InsertPages(settings) => {
            Some(Document::open(&settings.source, password.as_deref())?)
        }
        _ => None,
    };
    let image = match &job.operation {
        InsertOperation::InsertImage(settings) => Some(decode_image(&settings.image)?),
        InsertOperation::Watermark(settings) => match &settings.image {
            Some(path) => Some(decode_image(path)?),
            None => None,
        },
        _ => None,
    };

    let total = u32::try_from(job.inputs.len()).unwrap_or(u32::MAX);
    let mut entries: Vec<InsertEntryOutcome> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut planned_outputs: Vec<PathBuf> = Vec::new();
    for (index, input) in job.inputs.iter().enumerate() {
        check_cancel(observer)?;
        observer.progress(
            u32::try_from(index).unwrap_or(u32::MAX),
            total,
            job.operation.tool().as_str(),
        );
        let result = process_one(
            job,
            input,
            password.as_deref(),
            source_document.as_ref(),
            image.as_ref(),
            clock,
            context,
            observer,
            &mut planned_outputs,
        );
        match result {
            Ok(entry) => entries.push(entry),
            Err(err) if job.inputs.len() > 1 => {
                if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled {
                    return Err(err);
                }
                failures.push(format!("{}: {err}", input.display()));
            }
            Err(err) => return Err(err),
        }
    }
    observer.progress(total, total, job.operation.tool().as_str());
    if !failures.is_empty() {
        return Err(MpdfuError::BatchPartialFailure {
            failed: failures.len(),
            total: job.inputs.len(),
            action: format!(
                "review the failed document(s) and run them again: {}",
                failures.join("; ")
            ),
        });
    }

    let outputs: Vec<PathBuf> = entries.iter().map(|entry| entry.output.clone()).collect();
    let warnings: Vec<String> = entries
        .iter()
        .flat_map(|entry| entry.warnings.iter().cloned())
        .collect();
    let verb = match job.operation.tool() {
        InsertTool::Watermark => "watermarked",
        InsertTool::HeaderFooter => "added headers/footers to",
        InsertTool::PageNumbers => "numbered",
        InsertTool::InsertPages => "inserted pages into",
        InsertTool::InsertImage => "inserted images into",
        InsertTool::InsertLink => "inserted links into",
        InsertTool::Flatten => "flattened",
    };
    let planned = if context.dry_run {
        " (dry run; nothing written)"
    } else {
        ""
    };
    let summary = format!(
        "{verb} {} document(s) -> {} output(s){planned}",
        entries.len(),
        outputs.len()
    );
    Ok(InsertOutcome {
        entries,
        outputs,
        planned: context.dry_run,
        tool: job.operation.tool(),
        warnings,
        summary,
    })
}

/// Process one input document.
#[allow(
    clippy::too_many_arguments,
    reason = "internal helper threading the shared job resources through one document"
)]
fn process_one(
    job: &InsertJob,
    input: &Path,
    password: Option<&str>,
    source: Option<&Document>,
    image: Option<&PdfImage>,
    clock: &dyn Clock,
    context: &OperationContext,
    observer: &mut dyn InsertObserver,
    planned_outputs: &mut Vec<PathBuf>,
) -> Result<InsertEntryOutcome> {
    let mut document = Document::open(input, password)?;
    let pages_before = document.page_count();
    let output = plan_output(job, input, context)?;
    context.ensure_output_not_input(input, &output)?;
    if planned_outputs.iter().any(|planned| planned == &output) {
        return Err(usage(format!(
            "two inputs plan the same output '{}'; use --out-dir or rename one input",
            output.display()
        )));
    }

    let mut warnings = Vec::new();
    apply_operation(
        &mut document,
        &job.operation,
        source,
        image,
        clock,
        input,
        observer,
        &mut warnings,
    )?;
    if job.flatten && !matches!(job.operation, InsertOperation::Flatten(_)) {
        warnings.extend(flatten_document(&mut document, FlattenSettings::all())?);
    }
    if context.deterministic {
        document.normalize_timestamps(DETERMINISTIC_PDF_TIMESTAMP)?;
    }
    if context.dry_run {
        planned_outputs.push(output.clone());
        return Ok(InsertEntryOutcome {
            input: input.to_path_buf(),
            output,
            pages_before,
            pages_after: document.page_count(),
            warnings,
        });
    }
    let write_options = if context.overwrite {
        WriteOptions::default().overwrite()
    } else {
        WriteOptions::default()
    };
    let saved = document.save_as(&output, &write_options)?;
    warnings.extend(saved.warnings);
    planned_outputs.push(output.clone());
    Ok(InsertEntryOutcome {
        input: input.to_path_buf(),
        output,
        pages_before,
        pages_after: document.page_count(),
        warnings,
    })
}

/// Planned output for one input: explicit path or the runtime naming policy.
fn plan_output(job: &InsertJob, input: &Path, context: &OperationContext) -> Result<PathBuf> {
    if let Some(path) = &job.output {
        return context.ensure_output_writable(path);
    }
    let operation = match job.operation.tool() {
        InsertTool::Watermark => Operation::Watermark,
        InsertTool::HeaderFooter => Operation::HeaderFooter,
        InsertTool::PageNumbers => Operation::PageNumbers,
        InsertTool::InsertPages | InsertTool::InsertImage | InsertTool::InsertLink => {
            Operation::Insert
        }
        InsertTool::Flatten => Operation::Flatten,
    };
    context.plan_output(input, &operation)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one dispatch point for the shared per-document inputs"
)]
fn apply_operation(
    document: &mut Document,
    operation: &InsertOperation,
    source: Option<&Document>,
    image: Option<&PdfImage>,
    clock: &dyn Clock,
    input: &Path,
    observer: &mut dyn InsertObserver,
    warnings: &mut Vec<String>,
) -> Result<()> {
    match operation {
        InsertOperation::Watermark(settings) => {
            apply_watermark(document, settings, image, observer, warnings)
        }
        InsertOperation::HeaderFooter(settings) => {
            apply_header_footer(document, settings, clock, input, observer)
        }
        InsertOperation::PageNumbers(settings) => apply_page_numbers(document, settings, observer),
        InsertOperation::InsertPages(settings) => apply_insert_pages(
            document,
            settings,
            source.ok_or_else(|| usage("the source document was not opened"))?,
        ),
        InsertOperation::InsertImage(settings) => apply_insert_image(
            document,
            settings,
            image.ok_or_else(|| usage("the image was not decoded"))?,
            observer,
        ),
        InsertOperation::InsertLink(settings) => {
            apply_insert_link(document, settings, observer, warnings)
        }
        InsertOperation::Flatten(settings) => {
            warnings.extend(flatten_document(document, *settings)?);
            Ok(())
        }
    }
}

fn apply_watermark(
    document: &mut Document,
    settings: &WatermarkSettings,
    image: Option<&PdfImage>,
    observer: &mut dyn InsertObserver,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let pages = range::dedup(&range::selection(
        settings.pages.as_deref(),
        document.page_count(),
    )?);
    let mut replaced = 0_usize;
    for page in pages {
        check_cancel(observer)?;
        if let Some(text) = &settings.text {
            let overlay = TextOverlay {
                text: text.clone(),
                placement: settings.placement,
                font: settings.font,
                font_size: settings.font_size,
                color: settings.color,
                opacity: settings.opacity,
                rotation_degrees: settings.rotation_degrees,
            };
            replaced += document.add_text_overlay(page, &overlay)?.glyphs_replaced;
        } else if let Some(image) = image {
            let info = document.page_info(page)?;
            let width = (info.width_points * settings.image_scale).max(1.0);
            let height = (width * f64::from(image.height) / f64::from(image.width.max(1))).max(1.0);
            let rect = preset_rect(
                match settings.placement {
                    TextPlacement::Preset(preset) => preset,
                    TextPlacement::Absolute { .. } => TextPreset::Center,
                },
                info.width_points,
                info.height_points,
                width,
                height,
            );
            document.add_image_overlay(
                page,
                &ImageOverlay::new(image.clone(), rect).opacity(settings.opacity),
            )?;
        }
    }
    if replaced > 0 {
        warnings.push(format!(
            "{replaced} character(s) outside the WinAnsi font repertoire were drawn as '?'"
        ));
    }
    Ok(())
}

fn apply_header_footer(
    document: &mut Document,
    settings: &HeaderFooterSettings,
    clock: &dyn Clock,
    input: &Path,
    observer: &mut dyn InsertObserver,
) -> Result<()> {
    let page_count = document.page_count();
    let pages = range::dedup(&range::selection(settings.pages.as_deref(), page_count)?);
    let title = document.inspect().metadata.title;
    let date = clock.now();
    for page in pages {
        check_cancel(observer)?;
        let info = document.page_info(page)?;
        let values = PlaceholderValues::for_page(page, page_count, date, input, title.clone());
        for (template, top) in [(&settings.header, true), (&settings.footer, false)] {
            let Some(template) = template else {
                continue;
            };
            let expanded = expand_placeholders(template, &values);
            if expanded.is_empty() {
                continue;
            }
            let width = estimated_text_width(&expanded, settings.font_size, settings.font);
            let x = match settings.alignment {
                TextAlignment::Left => settings.margin_left,
                TextAlignment::Center => {
                    ((info.width_points - width) / 2.0).max(settings.margin_left)
                }
                TextAlignment::Right => {
                    (info.width_points - settings.margin_right - width).max(settings.margin_left)
                }
            };
            let y = if top {
                (info.height_points - settings.margin_top - settings.font_size).max(0.0)
            } else {
                settings.margin_bottom
            };
            let overlay = TextOverlay {
                text: expanded,
                placement: TextPlacement::Absolute { x, y },
                font: settings.font,
                font_size: settings.font_size,
                color: settings.color,
                opacity: 1.0,
                rotation_degrees: 0.0,
            };
            document.add_text_overlay(page, &overlay)?;
        }
    }
    Ok(())
}

fn apply_page_numbers(
    document: &mut Document,
    settings: &PageNumberSettings,
    observer: &mut dyn InsertObserver,
) -> Result<()> {
    let page_count = document.page_count();
    let pages = range::dedup(&range::selection(settings.pages.as_deref(), page_count)?);
    for page in pages {
        check_cancel(observer)?;
        let text = page_number_text(&settings.format, page, page_count, settings.start);
        let overlay = TextOverlay {
            text,
            placement: TextPlacement::Preset(settings.position),
            font: settings.font,
            font_size: settings.font_size,
            color: settings.color,
            opacity: 1.0,
            rotation_degrees: 0.0,
        };
        document.add_text_overlay(page, &overlay)?;
    }
    Ok(())
}

fn apply_insert_pages(
    document: &mut Document,
    settings: &InsertPagesSettings,
    source: &Document,
) -> Result<()> {
    let source_pages = range::dedup(&range::selection(
        settings.source_pages.as_deref(),
        source.page_count(),
    )?);
    let index = match settings.position {
        InsertPosition::Start => 0,
        InsertPosition::End => document.page_count(),
        InsertPosition::After { page } => {
            if page == 0 || page > document.page_count() {
                return Err(usage(format!(
                    "cannot insert after page {page}; the document has {} page(s)",
                    document.page_count()
                )));
            }
            page
        }
    };
    document.insert_pages_at(source, &source_pages, index)?;
    Ok(())
}

fn apply_insert_image(
    document: &mut Document,
    settings: &crate::insert::model::InsertImageSettings,
    image: &PdfImage,
    observer: &mut dyn InsertObserver,
) -> Result<()> {
    let pages = range::dedup(&range::selection(
        settings.pages.as_deref(),
        document.page_count(),
    )?);
    for page in pages {
        check_cancel(observer)?;
        let info = document.page_info(page)?;
        let rect = if let Some(rect) = settings.rect {
            rect
        } else {
            let width = settings.width.unwrap_or(info.width_points * 0.5).max(1.0);
            let height = settings.height.unwrap_or_else(|| {
                (width * f64::from(image.height) / f64::from(image.width.max(1))).max(1.0)
            });
            preset_rect(
                settings.placement,
                info.width_points,
                info.height_points,
                width,
                height,
            )
        };
        document.add_image_overlay(
            page,
            &ImageOverlay::new(image.clone(), rect).opacity(settings.opacity),
        )?;
    }
    Ok(())
}

fn apply_insert_link(
    document: &mut Document,
    settings: &InsertLinkSettings,
    observer: &mut dyn InsertObserver,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let pages = range::dedup(&range::selection(
        settings.pages.as_deref(),
        document.page_count(),
    )?);
    let border = if settings.border_width > 0.0 {
        Some(LinkBorder {
            width: settings.border_width,
            color: settings.border_color,
            dashed: false,
        })
    } else {
        None
    };
    let mut links = 0_usize;
    for page in pages {
        check_cancel(observer)?;
        let rect = match (settings.region, settings.text.as_deref()) {
            (Some(region), _) => Some(region),
            (None, Some(needle)) => {
                let found = document.find_text_region(page, needle)?;
                if found.is_none() {
                    warnings.push(format!(
                        "text '{needle}' was not found on page {page}; no link was added there"
                    ));
                }
                found
            }
            (None, None) => None,
        };
        let Some(rect) = rect else {
            continue;
        };
        let link = LinkAnnotation::new(page, rect, settings.url.clone())
            .border(border)
            .highlight(settings.highlight)
            .contents(settings.url.clone());
        document.add_link_annotation(&link)?;
        links += 1;
    }
    if links == 0 {
        warnings.push("no link was inserted".to_owned());
    }
    if settings.flatten && links > 0 {
        let summary = document.flatten_annotations(&AnnotationFlattenOptions::links())?;
        warnings.extend(summary.warnings);
    }
    Ok(())
}

/// Flatten the selected dynamic content into static page content.
fn flatten_document(document: &mut Document, settings: FlattenSettings) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    if settings.forms {
        let summary = document.flatten_form_fields(&FlattenOptions {
            flatten_annotations: false,
        })?;
        warnings.extend(summary.warnings);
    }
    if settings.annotations || settings.links {
        let summary = document.flatten_annotations(&AnnotationFlattenOptions {
            flatten_annotations: settings.annotations,
            flatten_links: settings.links,
        })?;
        warnings.extend(summary.warnings);
    }
    Ok(warnings)
}

/// Rectangle for a preset inside a page of `page_width` x `page_height`.
fn preset_rect(
    preset: TextPreset,
    page_width: f64,
    page_height: f64,
    width: f64,
    height: f64,
) -> PageBox {
    let x = match preset {
        TextPreset::TopLeft | TextPreset::MiddleLeft | TextPreset::BottomLeft => {
            IMAGE_PRESET_MARGIN
        }
        TextPreset::TopCenter | TextPreset::Center | TextPreset::BottomCenter => {
            ((page_width - width) / 2.0).max(0.0)
        }
        TextPreset::TopRight | TextPreset::MiddleRight | TextPreset::BottomRight => {
            (page_width - IMAGE_PRESET_MARGIN - width).max(0.0)
        }
    };
    let y = match preset {
        TextPreset::TopLeft | TextPreset::TopCenter | TextPreset::TopRight => {
            (page_height - IMAGE_PRESET_MARGIN - height).max(0.0)
        }
        TextPreset::MiddleLeft | TextPreset::Center | TextPreset::MiddleRight => {
            ((page_height - height) / 2.0).max(0.0)
        }
        TextPreset::BottomLeft | TextPreset::BottomCenter | TextPreset::BottomRight => {
            IMAGE_PRESET_MARGIN
        }
    };
    PageBox {
        x1: x,
        y1: y,
        x2: x + width,
        y2: y + height,
    }
}

/// Decode a PNG/JPEG file into RGB pixels, compositing transparency over
/// white so the PDF image needs no alpha channel.
fn decode_image(path: &Path) -> Result<PdfImage> {
    let bytes = std::fs::read(path).map_err(|err| MpdfuError::input_io(path, &err))?;
    let decoded = image::load_from_memory(&bytes).map_err(|err| {
        MpdfuError::unsupported(format!(
            "could not decode image '{}': {err} (PNG and JPEG are supported)",
            path.display()
        ))
    })?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut rgb =
        Vec::with_capacity(usize::try_from(u64::from(width) * u64::from(height) * 3).unwrap_or(0));
    for pixel in rgba.pixels() {
        let alpha = pixel[3];
        rgb.push(blend_channel(pixel[0], alpha));
        rgb.push(blend_channel(pixel[1], alpha));
        rgb.push(blend_channel(pixel[2], alpha));
    }
    PdfImage::new(width, height, ImageColorSpace::Rgb, rgb)
}

/// Composite one colour channel over a white background.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to the 0..=255 byte range before the cast"
)]
fn blend_channel(channel: u8, alpha: u8) -> u8 {
    let alpha = f64::from(alpha) / 255.0;
    let value = f64::from(channel) * alpha + 255.0 * (1.0 - alpha);
    value.round().clamp(0.0, 255.0) as u8
}

impl InsertOutcome {
    /// Convert to the frontend-neutral [`CommandOutcome`] (summary, detail,
    /// outputs, warnings, and JSON data).
    ///
    /// # Errors
    /// Internal error when the result cannot be serialised.
    pub fn into_command_outcome(self) -> Result<CommandOutcome> {
        let data = self.data()?;
        let inputs: Vec<PathBuf> = self
            .entries
            .iter()
            .map(|entry| entry.input.clone())
            .collect();
        let detail = self.detail();
        let mut outcome = CommandOutcome::new(self.summary.clone())
            .inputs(inputs)
            .outputs(self.outputs.clone())
            .detail(detail)
            .data(data);
        for warning in &self.warnings {
            outcome = outcome.warning(warning.clone());
        }
        Ok(outcome)
    }

    /// A compact JSON summary of one document for GUI status lines.
    #[must_use]
    pub fn document_summary(&self) -> serde_json::Value {
        json!({
            "documents": self.entries.len(),
            "outputs": self.outputs.len(),
            "planned": self.planned,
            "warnings": self.warnings.len(),
        })
    }
}

/// Text used for a header line, exposed for GUI previews.
#[must_use]
pub fn header_preview(settings: &HeaderFooterSettings, clock: &dyn Clock, pages: u32) -> String {
    let values = PlaceholderValues {
        page: Some(1),
        pages: Some(pages.max(1)),
        date: Some(clock.now()),
        filename: Some("document.pdf".to_owned()),
        stem: Some("document".to_owned()),
        title: Some("Document title".to_owned()),
    };
    let header = settings
        .header
        .as_deref()
        .map(|template| expand_placeholders(template, &values))
        .unwrap_or_default();
    let footer = settings
        .footer
        .as_deref()
        .map(|template| expand_placeholders(template, &values))
        .unwrap_or_default();
    format!("{header}\n{footer}").trim().to_owned()
}

/// Text used for a page-number preview, exposed for GUI previews.
#[must_use]
pub fn page_number_preview(settings: &PageNumberSettings, pages: u32) -> String {
    page_number_text(&settings.format, 1, pages.max(1), settings.start)
}

/// Font list used by GUI selectors.
pub const FONT_CHOICES: &[StandardFont] = &[
    StandardFont::Helvetica,
    StandardFont::HelveticaBold,
    StandardFont::HelveticaOblique,
    StandardFont::TimesRoman,
    StandardFont::TimesBold,
    StandardFont::TimesItalic,
    StandardFont::Courier,
    StandardFont::CourierBold,
];

/// Highlight modes used by GUI selectors.
pub const HIGHLIGHT_CHOICES: &[LinkHighlight] = &[
    LinkHighlight::None,
    LinkHighlight::Invert,
    LinkHighlight::Outline,
    LinkHighlight::Push,
];

#[cfg(test)]
mod tests {
    use super::{decode_image, preset_rect};
    use mpdfu_engine::TextPreset;

    #[test]
    fn preset_rect_is_inside_the_page() {
        for preset in [
            TextPreset::TopLeft,
            TextPreset::TopCenter,
            TextPreset::TopRight,
            TextPreset::MiddleLeft,
            TextPreset::Center,
            TextPreset::MiddleRight,
            TextPreset::BottomLeft,
            TextPreset::BottomCenter,
            TextPreset::BottomRight,
        ] {
            let rect = preset_rect(preset, 612.0, 792.0, 100.0, 50.0);
            assert!(rect.x1 >= 0.0 && rect.x2 <= 612.0, "{preset:?}");
            assert!(rect.y1 >= 0.0 && rect.y2 <= 792.0, "{preset:?}");
            assert!((rect.width() - 100.0).abs() < f64::EPSILON);
            assert!((rect.height() - 50.0).abs() < f64::EPSILON);
        }
    }

    #[test]
    fn undecodable_image_is_an_unsupported_error() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("not-an-image.png");
        std::fs::write(&path, b"definitely not a png")?;
        let err = decode_image(&path).err().ok_or("must fail")?;
        assert_eq!(err.exit_code(), 5);
        Ok(())
    }

    #[test]
    fn missing_image_is_an_input_error() {
        let err = decode_image(std::path::Path::new("missing-image-file.png"))
            .err()
            .unwrap_or_else(|| mpdfu_runtime::MpdfuError::internal("expected failure"));
        assert_eq!(err.exit_code(), 3);
    }
}
