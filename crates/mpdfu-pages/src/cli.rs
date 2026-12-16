//! CLI handler module for the page-tools verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here; this module owns verb parsing, the human report, and
//! the structured JSON result for each verb. `inspect` is implemented
//! against the engine; the remaining page verbs are registered stubs
//! that return the uniform not-implemented usage error (exit `2`) until
//! their feature work lands in this file.

use std::fmt::Write as _;
use std::path::PathBuf;

use mpdfu_engine::{DocumentInfo, PdfEngine};
use mpdfu_runtime::command::not_implemented_usage;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};

/// Dispatch one page-tools invocation to its verb handler.
///
/// # Errors
/// Returns the verb handler's error: usage for malformed arguments and
/// unimplemented verbs, and the engine's mapped categories (exit `3`
/// missing input, `4` password, `5` unsupported input) for `inspect`.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "inspect" => inspect(invocation),
        "merge" | "split" | "extract" | "rotate" | "mix" => {
            Err(not_implemented_usage(&invocation.verb))
        }
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the pages domain"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "inspect",
        usage: "<INPUT>",
        handler: dispatch,
    },
    VerbHandler {
        verb: "merge",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "split",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "extract",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "rotate",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "mix",
        usage: "[ARGS]...",
        handler: dispatch,
    },
];

/// `inspect` handler: one input path, engine inspection, text + JSON data.
///
/// # Errors
/// Usage when the argument shape is wrong; otherwise the engine error
/// for the input (missing, password, or unsupported categories).
pub fn inspect(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut after_terminator = false;
    for arg in &invocation.args {
        if !after_terminator && arg == "--" {
            after_terminator = true;
            continue;
        }
        if !after_terminator && arg.starts_with('-') && arg.as_str() != "-" {
            return Err(MpdfuError::usage(format!(
                "inspect: unknown option '{arg}' (global flags such as --password and --json may appear before or after the verb)"
            )));
        }
        inputs.push(PathBuf::from(arg));
    }
    if inputs.len() != 1 {
        return Err(MpdfuError::usage(
            "inspect requires exactly one input file: usage: mpdfu inspect <INPUT>",
        ));
    }
    let input = inputs.into_iter().next().ok_or_else(|| {
        MpdfuError::usage("inspect requires exactly one input file: usage: mpdfu inspect <INPUT>")
    })?;
    let password = invocation.context.password_text();
    let info = PdfEngine::new().inspect_document_with_password(&input, password.as_deref())?;
    let data = serde_json::to_value(&info).map_err(|err| {
        MpdfuError::internal(format!("could not serialise inspection result: {err}"))
    })?;
    let summary = format!(
        "{} page(s), PDF {}, encrypted: {}",
        info.page_count,
        info.pdf_version,
        yes_no(info.encryption.encrypted)
    );
    let mut outcome = CommandOutcome::new(summary)
        .inputs(vec![input.clone()])
        .detail(format_inspect_human(&input, &info))
        .data(data);
    if invocation.context.dry_run {
        outcome = outcome.warning("dry-run: inspect is read-only; no files were written");
    }
    Ok(outcome)
}

/// Render the human-readable inspection report for `info`.
///
/// Covers every [`DocumentInfo`] fact: page geometry and rotation,
/// version, encryption, signatures, annotations, form fields, outlines,
/// embedded files, and metadata.
#[must_use]
pub fn format_inspect_human(input: &std::path::Path, info: &DocumentInfo) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "File: {}", input.display());
    let _ = writeln!(out, "PDF version: {}", info.pdf_version);
    let _ = writeln!(out, "Pages: {}", info.page_count);
    let _ = writeln!(out, "Linearized: {}", yes_no(info.linearized));
    let _ = writeln!(out, "Tagged: {}", yes_no(info.tagged));
    let _ = writeln!(out, "Encrypted: {}", encryption_line(&info.encryption));
    let signatures = if info.has_signatures {
        "present"
    } else {
        "none"
    };
    let _ = writeln!(out, "Signatures: {signatures}");
    let _ = writeln!(out, "Annotations: {} total", info.annotations.len());
    let _ = writeln!(out, "Form fields: {}", info.form_fields.len());
    let _ = writeln!(out, "Outlines: {}", info.outlines.len());
    let _ = writeln!(out, "Embedded files: {}", info.embedded_files.len());
    let _ = writeln!(out, "\nPages:");
    if info.pages.is_empty() {
        out.push_str("  (none)\n");
    }
    for page in &info.pages {
        let _ = writeln!(
            out,
            "  {}: {}x{} pt, media {}, crop {}, rotation {} degrees, {} annotation(s)",
            page.page_number,
            fmt_num(page.width_points),
            fmt_num(page.height_points),
            fmt_box(page.media_box),
            fmt_box(page.crop_box),
            page.rotation_degrees,
            page.annotation_count,
        );
    }
    append_inventory(&mut out, info);
    append_metadata(&mut out, &info.metadata);
    out
}

fn append_inventory(out: &mut String, info: &DocumentInfo) {
    let _ = writeln!(out, "\nOutlines:");
    if info.outlines.is_empty() {
        out.push_str("  (none)\n");
    }
    for entry in &info.outlines {
        let level = usize::try_from(entry.level.max(1)).unwrap_or(1);
        let indent = "  ".repeat(level.saturating_mul(2));
        let target = entry
            .page_number
            .map_or_else(|| "no page".to_owned(), |page| format!("page {page}"));
        let _ = writeln!(out, "{indent}{} ({target})", entry.title);
    }

    let _ = writeln!(out, "\nForm fields:");
    if info.form_fields.is_empty() {
        out.push_str("  (none)\n");
    }
    for field in &info.form_fields {
        let value = field.value.as_deref().unwrap_or("(none)");
        let _ = writeln!(out, "  {} ({}): {value}", field.name, field.field_type);
    }

    let _ = writeln!(out, "\nAnnotations:");
    if info.annotations.is_empty() {
        out.push_str("  (none)\n");
    }
    for annotation in &info.annotations {
        let title = annotation.title.as_deref().unwrap_or("(no title)");
        let contents = annotation.contents.as_deref().unwrap_or("");
        let contents_suffix = if contents.is_empty() {
            String::new()
        } else {
            format!(" - {contents}")
        };
        let _ = writeln!(
            out,
            "  page {}: {} \"{}\"{} rect {}",
            annotation.page_number,
            annotation.subtype,
            title,
            contents_suffix,
            fmt_box(annotation.rect),
        );
    }

    let _ = writeln!(out, "\nEmbedded files:");
    if info.embedded_files.is_empty() {
        out.push_str("  (none)\n");
    }
    for file in &info.embedded_files {
        let mime = file.mime_type.as_deref().unwrap_or("(unknown type)");
        let description = file.description.as_deref().unwrap_or("(no description)");
        let _ = writeln!(out, "  {} ({mime}): {description}", file.name);
    }
}

fn append_metadata(out: &mut String, metadata: &mpdfu_engine::DocumentMetadata) {
    let _ = writeln!(out, "\nMetadata:");
    let _ = writeln!(out, "  Title: {}", or_none(metadata.title.as_deref()));
    let _ = writeln!(out, "  Author: {}", or_none(metadata.author.as_deref()));
    let _ = writeln!(out, "  Subject: {}", or_none(metadata.subject.as_deref()));
    let _ = writeln!(out, "  Keywords: {}", or_none(metadata.keywords.as_deref()));
    let _ = writeln!(out, "  Creator: {}", or_none(metadata.creator.as_deref()));
    let _ = writeln!(out, "  Producer: {}", or_none(metadata.producer.as_deref()));
    let _ = writeln!(
        out,
        "  CreationDate: {}",
        or_none(metadata.creation_date.as_deref())
    );
    let _ = writeln!(
        out,
        "  ModDate: {}",
        or_none(metadata.modification_date.as_deref())
    );
    let _ = writeln!(out, "  Trapped: {}", or_none(metadata.trapped.as_deref()));
    for (key, value) in &metadata.custom {
        let _ = writeln!(out, "  {key}: {value}");
    }
}

fn encryption_line(encryption: &mpdfu_engine::EncryptionInfo) -> String {
    if !encryption.encrypted {
        return "no".to_owned();
    }
    let mut parts: Vec<String> = vec!["yes".to_owned()];
    if let (Some(version), Some(revision)) = (encryption.version, encryption.revision) {
        parts.push(format!("V{version}/R{revision}"));
    }
    if let Some(bits) = encryption.key_length_bits {
        parts.push(format!("{bits}-bit"));
    }
    parts.join(", ")
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn or_none(value: Option<&str>) -> &str {
    value.unwrap_or("(none)")
}

fn fmt_num(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn fmt_box(value: Option<mpdfu_engine::PageBox>) -> String {
    match value {
        Some(b) => format!(
            "[{} {} {} {}]",
            fmt_num(b.x1),
            fmt_num(b.y1),
            fmt_num(b.x2),
            fmt_num(b.y2)
        ),
        None => "(none)".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{HANDLERS, dispatch, format_inspect_human};
    use mpdfu_engine::DocumentInfo;
    use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext};

    #[test]
    fn handlers_match_the_pages_verbs() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(
            verbs,
            vec!["inspect", "merge", "split", "extract", "rotate", "mix"]
        );
    }

    fn dispatch_err(invocation: &CommandInvocation) -> mpdfu_runtime::MpdfuError {
        match dispatch(invocation) {
            Ok(_) => MpdfuError::internal("dispatch unexpectedly succeeded"),
            Err(err) => err,
        }
    }

    #[test]
    fn stub_verbs_return_usage_not_implemented() {
        for verb in ["merge", "split", "extract", "rotate", "mix"] {
            let invocation = CommandInvocation::new(verb, Vec::new(), OperationContext::new());
            let err = dispatch_err(&invocation);
            assert_eq!(err.exit_code(), 2, "stub verb {verb}");
            assert!(err.to_string().contains("not implemented yet"));
        }
    }

    #[test]
    fn unknown_pages_command_is_usage() {
        let invocation = CommandInvocation::new("bogus", Vec::new(), OperationContext::new());
        let err = dispatch_err(&invocation);
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn inspect_requires_exactly_one_input() {
        for args in [Vec::new(), vec!["a.pdf".to_owned(), "b.pdf".to_owned()]] {
            let invocation = CommandInvocation::new("inspect", args, OperationContext::new());
            let err = dispatch_err(&invocation);
            assert_eq!(err.exit_code(), 2);
        }
        let invocation = CommandInvocation::new(
            "inspect",
            vec!["--bogus".to_owned()],
            OperationContext::new(),
        );
        let err = dispatch_err(&invocation);
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn inspect_treats_tokens_after_the_terminator_as_paths() {
        // `--weird.pdf` after `--` is a path (missing here), not an
        // unknown option, so the engine reports exit 3 rather than 2.
        let invocation = CommandInvocation::new(
            "inspect",
            vec!["--".to_owned(), "--weird.pdf".to_owned()],
            OperationContext::new(),
        );
        let err = dispatch_err(&invocation);
        assert_eq!(err.exit_code(), 3);
    }

    #[test]
    fn human_report_covers_every_fact_group() {
        let mut info = DocumentInfo {
            page_count: 1,
            pdf_version: "1.7".to_owned(),
            has_signatures: true,
            ..DocumentInfo::default()
        };
        info.pages.push(mpdfu_engine::PageInfo {
            page_number: 1,
            media_box: Some(mpdfu_engine::PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 612.0,
                y2: 792.0,
            }),
            crop_box: None,
            rotation_degrees: 90,
            width_points: 792.0,
            height_points: 612.0,
            annotation_count: 1,
        });
        info.metadata.title = Some("A Title".to_owned());
        let text = format_inspect_human(std::path::Path::new("a.pdf"), &info);
        for expected in [
            "File: a.pdf",
            "PDF version: 1.7",
            "Pages: 1",
            "Signatures: present",
            "612",
            "rotation 90",
            "Title: A Title",
            "Outlines:",
            "Form fields:",
            "Annotations:",
            "Embedded files:",
            "Metadata:",
        ] {
            assert!(text.contains(expected), "report missing {expected:?}");
        }
    }
}
