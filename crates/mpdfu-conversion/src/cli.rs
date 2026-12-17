//! Domain-owned CLI handlers for the conversion verbs.
//!
//! `image2pdf` and `scan` parse their own flags from the invocation (global
//! flags are already removed by the CLI frontend), delegate to the shared
//! controllers, and return a [`CommandOutcome`]. Handlers never print to
//! stdout. `convert` remains a registered stub.

use std::path::{Path, PathBuf};

use mpdfu_runtime::command::not_implemented_usage;
use mpdfu_runtime::naming::{Operation, ensure_writable, output_path_with_base};
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};
use serde_json::json;

use crate::image2pdf::{
    FitMode, Image2PdfOutcome, Image2PdfTask, OcrRequest, OrderMode, PageOrientation,
    PageSizeOption, build_document,
};
use crate::ocr_hook::CliOcrAssistant;
use crate::scan::{ScanForm, ScanOutcome, ScanTask, run_scan_with_default_ocr};
use crate::scanner::{
    CapturePreferences, backend_by_id, load_preferences_from_env, save_preferences_to_env,
};

/// Dispatch one conversion invocation to its verb handler.
///
/// # Errors
/// Typed errors from the verb handler, or a usage error for an unknown verb.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "image2pdf" => handle_image2pdf(invocation),
        "scan" => handle_scan(invocation),
        "convert" => Err(not_implemented_usage(&invocation.verb)),
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the conversion domain"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "image2pdf",
        usage: "<INPUT>... [--page-size SIZE] [--orientation DIR] [--fit MODE] [--ocr]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "scan",
        usage: "[--backend ID] [--device ID] [--dpi N] [--list-devices]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "convert",
        usage: "[ARGS]...",
        handler: dispatch,
    },
];

fn value(args: &[String], index: &mut usize, inline: Option<String>, name: &str) -> Result<String> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(MpdfuError::usage(format!("{name} needs a value")));
        }
        return Ok(value);
    }
    let next = args
        .get(*index + 1)
        .ok_or_else(|| MpdfuError::usage(format!("{name} needs a value")))?;
    *index += 1;
    Ok(next.clone())
}

fn optional_path(text: Option<String>) -> Option<PathBuf> {
    text.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Parse the `image2pdf` arguments into a shared task and an explicit output.
///
/// Public so frontends can prove their form produces the same task as the CLI
/// flags (the CLI/GUI equivalence seam).
///
/// # Errors
/// Usage error for unknown flags, missing values, or invalid option text.
pub fn parse_image_args(args: &[String]) -> Result<(Image2PdfTask, Option<PathBuf>)> {
    let mut task = Image2PdfTask::new(Vec::new());
    let mut out = None;
    let mut positional = false;
    let mut index = 0_usize;
    while index < args.len() {
        let token = &args[index];
        if positional {
            task.inputs.push(PathBuf::from(token));
            index += 1;
            continue;
        }
        if token == "--" {
            positional = true;
            index += 1;
            continue;
        }
        if !token.starts_with('-') {
            task.inputs.push(PathBuf::from(token));
            index += 1;
            continue;
        }
        let (name, inline) = match token.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (token.as_str(), None),
        };
        match name {
            "--page-size" => {
                task.layout.page = PageSizeOption::parse(&value(args, &mut index, inline, name)?)?;
            }
            "--orientation" => {
                task.layout.orientation =
                    PageOrientation::parse(&value(args, &mut index, inline, name)?)?;
            }
            "--margin" => {
                let raw = value(args, &mut index, inline, name)?;
                task.layout.margin_points = raw
                    .parse()
                    .map_err(|_| MpdfuError::usage("--margin must be a number of points"))?;
            }
            "--fit" => {
                task.layout.fit = FitMode::parse(&value(args, &mut index, inline, name)?)?;
            }
            "--actual-dpi" => {
                let raw = value(args, &mut index, inline, name)?;
                task.layout.actual_dpi = raw
                    .parse()
                    .map_err(|_| MpdfuError::usage("--actual-dpi must be a number"))?;
            }
            "--order" => {
                task.layout.order = OrderMode::parse(&value(args, &mut index, inline, name)?)?;
            }
            "--ocr" => {
                task.ocr = Some(OcrRequest::default());
            }
            "--ocr-lang" => {
                let request = task.ocr.get_or_insert_with(OcrRequest::default);
                request.languages = value(args, &mut index, inline, name)?;
            }
            "--ocr-helper" => {
                let request = task.ocr.get_or_insert_with(OcrRequest::default);
                request.helper = optional_path(Some(value(args, &mut index, inline, name)?));
            }
            "--ocr-tessdata" => {
                let request = task.ocr.get_or_insert_with(OcrRequest::default);
                request.tessdata = optional_path(Some(value(args, &mut index, inline, name)?));
            }
            "--ocr-dpi" => {
                let request = task.ocr.get_or_insert_with(OcrRequest::default);
                let raw = value(args, &mut index, inline, name)?;
                request.dpi = raw
                    .parse()
                    .map_err(|_| MpdfuError::usage("--ocr-dpi must be a whole number"))?;
            }
            "--out" => {
                out = optional_path(Some(value(args, &mut index, inline, name)?));
            }
            "--base-stem" => {
                task.base_stem = Some(value(args, &mut index, inline, name)?);
            }
            other => {
                return Err(MpdfuError::usage(format!(
                    "unknown 'image2pdf' flag '{other}'"
                )));
            }
        }
        index += 1;
    }
    if task.inputs.is_empty() {
        return Err(MpdfuError::usage(
            "image2pdf needs at least one <INPUT> image file",
        ));
    }
    Ok((task, out))
}

/// Plan the image-to-PDF output path with the runtime naming/collision policy.
///
/// # Errors
/// Usage or collision errors from the runtime naming helpers.
pub fn plan_image_output(
    task: &Image2PdfTask,
    explicit: Option<&Path>,
    context: &mpdfu_runtime::OperationContext,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return context.ensure_output_writable(path);
    }
    let stem = task.base_stem.clone().unwrap_or_else(|| {
        task.inputs
            .first()
            .and_then(|path| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "images".to_owned())
    });
    let dir = context
        .out_dir
        .as_deref()
        .or_else(|| task.inputs.first().and_then(|input| input.parent()));
    let path = output_path_with_base(&stem, "pdf", &Operation::Image2Pdf, dir)?;
    ensure_writable(&path, context.overwrite)
}

/// Run the `image2pdf` verb.
///
/// # Errors
/// Typed errors for missing/corrupt images, invalid flags, OCR helper
/// failures, collisions, and write errors.
pub fn handle_image2pdf(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let (task, out) = parse_image_args(&invocation.args)?;
    task.validate()?;
    let output = plan_image_output(&task, out.as_deref(), &invocation.context)?;
    for input in &task.inputs {
        invocation.context.ensure_output_not_input(input, &output)?;
    }
    if invocation.context.dry_run {
        let planned = Image2PdfOutcome {
            inputs: task
                .inputs
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            output: output.display().to_string(),
            pages: 0,
            page_size: task.layout.page.as_str().to_owned(),
            orientation: task.layout.orientation.as_str().to_owned(),
            fit: task.layout.fit.as_str().to_owned(),
            order: task.layout.order.as_str().to_owned(),
            placements: Vec::new(),
            ocr: task.ocr.is_some(),
            ocr_words: 0,
            warnings: vec!["dry run: no PDF was written and no OCR helper was started".to_owned()],
        };
        return Ok(CommandOutcome::new("planned image2pdf output (dry run)")
            .inputs(task.inputs.clone())
            .outputs(vec![output])
            .data(planned.to_value()));
    }

    let assistant = CliOcrAssistant;
    let ocr: Option<&dyn crate::image2pdf::OcrAssistant> = task
        .ocr
        .as_ref()
        .map(|_| &assistant as &dyn crate::image2pdf::OcrAssistant);
    let built = build_document(&task, &invocation.context, ocr)?;
    let write = invocation.context.write_output(&output, &built.bytes)?;
    let pages = u32::try_from(built.placements.len()).unwrap_or(u32::MAX);
    let outcome = Image2PdfOutcome {
        inputs: built
            .placements
            .iter()
            .map(|page| page.source.clone())
            .collect(),
        output: output.display().to_string(),
        pages,
        page_size: task.layout.page.as_str().to_owned(),
        orientation: task.layout.orientation.as_str().to_owned(),
        fit: task.layout.fit.as_str().to_owned(),
        order: task.layout.order.as_str().to_owned(),
        placements: built.placements.clone(),
        ocr: task.ocr.is_some(),
        ocr_words: 0,
        warnings: built.warnings.clone(),
    };
    let mut command = CommandOutcome::new(format!(
        "created {pages} page(s) from {} image(s)",
        built.placements.len()
    ))
    .inputs(task.inputs.clone())
    .outputs(vec![output])
    .detail(format!(
        "wrote {} (mode: {})",
        outcome.output,
        write.as_str()
    ))
    .data(outcome.to_value());
    for warning in built.warnings {
        command = command.warning(warning);
    }
    Ok(command)
}

/// Parse `scan` flags on top of persisted preferences.
fn parse_scan_args(args: &[String]) -> Result<(ScanForm, bool, bool, bool)> {
    let mut prefs: CapturePreferences = load_preferences_from_env().unwrap_or_default();
    let mut form = ScanForm {
        backend: prefs.settings.backend.clone(),
        device: prefs.settings.device.clone().unwrap_or_default(),
        dpi: prefs.settings.dpi.to_string(),
        color: prefs.settings.color.as_str().to_owned(),
        duplex: prefs.settings.duplex.as_str().to_owned(),
        page_size: prefs.settings.page_size.clone(),
        multi_page: prefs.settings.multi_page,
        timeout_secs: prefs.settings.timeout_secs.to_string(),
        max_pages: prefs.settings.max_pages.to_string(),
        ..ScanForm::default()
    };
    let mut list_devices = false;
    let mut list_backends = false;
    let mut save_settings = false;
    let mut index = 0_usize;
    while index < args.len() {
        let token = &args[index];
        let (name, inline) = match token.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (token.as_str(), None),
        };
        match name {
            "--backend" => form.backend = value(args, &mut index, inline, name)?,
            "--device" => form.device = value(args, &mut index, inline, name)?,
            "--dpi" => form.dpi = value(args, &mut index, inline, name)?,
            "--color" => form.color = value(args, &mut index, inline, name)?,
            "--duplex" => form.duplex = value(args, &mut index, inline, name)?,
            "--page-size" => form.page_size = value(args, &mut index, inline, name)?,
            "--timeout" => form.timeout_secs = value(args, &mut index, inline, name)?,
            "--max-pages" => form.max_pages = value(args, &mut index, inline, name)?,
            "--base-stem" => form.base_stem = value(args, &mut index, inline, name)?,
            "--out-dir" => form.out_dir = value(args, &mut index, inline, name)?,
            "--multi-page" => form.multi_page = true,
            "--single-page" => form.multi_page = false,
            "--ocr" => form.ocr = true,
            "--ocr-lang" => form.ocr_lang = value(args, &mut index, inline, name)?,
            "--ocr-helper" => form.ocr_helper = value(args, &mut index, inline, name)?,
            "--ocr-tessdata" => form.ocr_tessdata = value(args, &mut index, inline, name)?,
            "--ocr-dpi" => {
                let raw = value(args, &mut index, inline, name)?;
                form.ocr_dpi = raw
                    .parse()
                    .map_err(|_| MpdfuError::usage("--ocr-dpi must be a whole number"))?;
            }
            "--list-devices" => list_devices = true,
            "--list-backends" => list_backends = true,
            "--save-settings" => save_settings = true,
            other => {
                return Err(MpdfuError::usage(format!("unknown 'scan' flag '{other}'")));
            }
        }
        index += 1;
    }
    if form.backend == "mock" {
        return Err(MpdfuError::usage(
            "the mock scanner backend is for tests only and is not available from the CLI",
        ));
    }
    // Only recognized platform backends are accepted from the CLI.
    let _ = backend_by_id(&form.backend)?;
    prefs.settings = form.build_task()?.settings;
    Ok((form, list_devices, list_backends, save_settings))
}

/// Plan the deterministic scan output path with the runtime collision policy.
///
/// # Errors
/// Collision or naming errors from the runtime.
pub fn plan_scan_output(
    task: &ScanTask,
    context: &mpdfu_runtime::OperationContext,
) -> Result<PathBuf> {
    let stem = task.base_stem.clone().unwrap_or_else(|| "scan".to_owned());
    let name = format!("{stem}-scan.pdf");
    let path = match &context.out_dir {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    };
    ensure_writable(&path, context.overwrite)
}

/// Run the `scan` verb.
///
/// # Errors
/// Typed errors for an unavailable backend, absent device, timeout,
/// cancellation, collision, and write failure.
pub fn handle_scan(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    if invocation.args.is_empty() {
        return Err(MpdfuError::usage(
            "scan needs a choice: --list-devices, --list-backends, or capture settings such as --backend and --dpi; run 'mpdfu scan --help'",
        ));
    }
    let (form, list_devices, list_backends, save_settings) = parse_scan_args(&invocation.args)?;
    let task = form.build_task()?;
    // Validate every option, including the page size and output collision,
    // before contacting any helper or device.
    task.validate()?;
    let _ = PageSizeOption::parse(&form.page_size)?;
    let output = plan_scan_output(&task, &invocation.context)?;
    if save_settings {
        save_preferences_to_env(&CapturePreferences {
            settings: task.settings.clone(),
            backend: form.backend.clone(),
        })?;
    }

    if list_backends {
        let backends = crate::scanner::platform_backends()
            .iter()
            .map(|backend| {
                json!({
                    "id": backend.id(),
                    "label": backend.label(),
                    "available": backend.availability().is_ok(),
                })
            })
            .collect::<Vec<_>>();
        return Ok(CommandOutcome::new("listed local scanner backends")
            .data(json!({ "backends": backends, "default": form.backend })));
    }

    if invocation.context.dry_run {
        return Ok(CommandOutcome::new("planned scan output (dry run)")
            .outputs(vec![output.clone()])
            .data(json!({
                "backend": form.backend,
                "device": form.device,
                "output": output.display().to_string(),
                "dry_run": true,
                "helper_status": "not_checked",
            })));
    }

    let backend = form.backend()?;
    backend.availability().map_err(|err| {
        let mut message = err.to_string();
        message.push(' ');
        message.push_str(&crate::scanner::absent_backend_message());
        MpdfuError::unsupported(message)
    })?;

    if list_devices {
        let devices = backend.list_devices()?;
        return Ok(
            CommandOutcome::new(format!("{} scanner device(s) found", devices.len()))
                .data(json!({ "backend": backend.id(), "devices": devices })),
        );
    }

    let built = run_scan_with_default_ocr(
        &task,
        &invocation.context,
        backend.as_ref(),
        &mut crate::scanner::NoopCaptureObserver,
    )?;
    let write = invocation.context.write_output(&output, &built.bytes)?;
    let outcome: ScanOutcome = built.outcome;
    let mut command = CommandOutcome::new(format!("scanned {} page(s)", outcome.pages))
        .outputs(vec![output.clone()])
        .detail(format!(
            "wrote {} via {} (mode: {})",
            output.display(),
            outcome.backend,
            write.as_str()
        ))
        .data(json!({
            "output": output.display().to_string(),
            "scan": outcome,
        }));
    for warning in &outcome.warnings {
        command = command.warning(warning.clone());
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::{HANDLERS, dispatch, parse_image_args};
    use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext};

    #[test]
    fn handlers_cover_the_conversion_verbs() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(verbs, vec!["image2pdf", "scan", "convert"]);
        let invocation = CommandInvocation::new("convert", Vec::new(), OperationContext::new());
        let err = match dispatch(&invocation) {
            Ok(_) => MpdfuError::internal("stub verb unexpectedly succeeded"),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn image_args_parse_layout_and_ocr_flags() -> Result<(), MpdfuError> {
        let args: Vec<String> = [
            "a.png",
            "b.png",
            "--page-size=letter",
            "--orientation",
            "landscape",
            "--fit",
            "crop",
            "--ocr",
            "--ocr-lang",
            "eng",
        ]
        .iter()
        .map(|item| (*item).to_owned())
        .collect();
        let (task, out) = parse_image_args(&args)?;
        assert_eq!(task.inputs.len(), 2);
        assert_eq!(task.layout.page.as_str(), "letter");
        assert_eq!(task.layout.orientation.as_str(), "landscape");
        assert_eq!(task.layout.fit.as_str(), "crop");
        assert!(task.ocr.is_some());
        assert!(out.is_none());
        Ok(())
    }

    #[test]
    fn mock_backend_is_rejected_from_the_cli() {
        let invocation = CommandInvocation::new(
            "scan",
            vec!["--backend".to_owned(), "mock".to_owned()],
            OperationContext::new(),
        );
        let err = match dispatch(&invocation) {
            Ok(_) => MpdfuError::internal("mock backend unexpectedly accepted"),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("tests only"));
    }
}
