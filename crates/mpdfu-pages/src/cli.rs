//! CLI handler module for the page-tools verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here; this module owns verb parsing, the human report, and
//! the structured JSON result for each verb. Every handler parses its own
//! flags from [`CommandInvocation::args`] (global flags are already
//! removed by the frontend), builds a serializable
//! [`crate::options::PageTask`], and runs it through the shared
//! [`crate::ops`] implementation - the same code the GUI controller uses.
//!
//! Global behaviour comes from [`OperationContext`]: `--out-dir`,
//! `--overwrite`, `--dry-run`, `--deterministic`, and the resolved
//! password. Handlers never print; they return [`CommandOutcome`] and let
//! the frontend render it.

use std::fmt::Write as _;
use std::path::PathBuf;

use mpdfu_engine::{DocumentInfo, PageSize, PdfEngine};
use mpdfu_runtime::{
    CommandInvocation, CommandOutcome, MpdfuError, OperationContext, Result, VerbHandler,
};

use crate::ops::{NoopObserver, execute_task};
use crate::options::{
    BlankInsertion, ExtractOptions, FormCollisionPolicy, InputSpec, MergeOptions, MixOptions,
    OutlinePolicy, PageTask, RotateOptions, RotationMode, SplitMode, SplitOptions, ToolOptions,
};

/// Dispatch one page-tools invocation to its verb handler.
///
/// # Errors
/// Returns the verb handler's error: usage for malformed arguments, and
/// the shared taxonomy for input, password, unsupported-input, and
/// output-collision failures.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "inspect" => inspect(invocation),
        "merge" => merge(invocation),
        "split" => split(invocation),
        "extract" => extract(invocation),
        "rotate" => rotate(invocation),
        "mix" => mix(invocation),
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
        usage: "<INPUT>... [--pages <RANGE>] [--out <STEM>] [--blank-pages <N>] \
                [--blank-size letter|a4|WxH] [--outlines keep|drop|prefix] \
                [--form-collisions rename|drop|fail]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "split",
        usage: "<INPUT> (--at <PAGES> | --every <N> | --target-size <SIZE> | \
                --bookmark-level <N> [--bookmark-regex <REGEX>]) [--out <STEM>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "extract",
        usage: "<INPUT> --pages <RANGE> [--separate] [--out <STEM>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "rotate",
        usage: "<INPUT>... --angle <DEG> [--pages <RANGE>]... [--mode absolute|delta]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "mix",
        usage: "<INPUT> <INPUT>... [--pages <RANGE>]... [--reverse] [--out <STEM>]",
        handler: dispatch,
    },
];

/// One raw verb argument, with whether it came after the `--` terminator.
struct Token {
    text: String,
    after_terminator: bool,
}

/// Cursor over a verb's arguments.
struct Tokens<'a> {
    args: &'a [String],
    index: usize,
    after_terminator: bool,
}

impl<'a> Tokens<'a> {
    fn new(args: &'a [String]) -> Self {
        Self {
            args,
            index: 0,
            after_terminator: false,
        }
    }

    fn next_token(&mut self) -> Option<Token> {
        let text = self.args.get(self.index)?.clone();
        self.index += 1;
        if !self.after_terminator && text == "--" {
            self.after_terminator = true;
            return self.next_token();
        }
        Some(Token {
            text,
            after_terminator: self.after_terminator,
        })
    }

    /// Value of a flag: either attached (`--flag=value`) or the next token.
    fn value(&mut self, token: &Token, flag: &str) -> Result<String> {
        if let Some((_, value)) = token.text.split_once('=') {
            if value.is_empty() {
                return Err(MpdfuError::usage(format!(
                    "option '{flag}' requires a value"
                )));
            }
            return Ok(value.to_owned());
        }
        match self.args.get(self.index) {
            Some(value) => {
                self.index += 1;
                Ok(value.clone())
            }
            None => Err(MpdfuError::usage(format!(
                "option '{flag}' requires a value"
            ))),
        }
    }
}

fn flag_name(token: &Token) -> &str {
    token
        .text
        .split_once('=')
        .map_or(token.text.as_str(), |(name, _)| name)
}

fn is_flag(token: &Token) -> bool {
    !token.after_terminator && token.text.starts_with('-') && token.text != "-"
}

fn unknown_option(verb: &str, token: &Token) -> MpdfuError {
    MpdfuError::usage(format!(
        "{verb}: unknown option '{}' (global flags such as --json and --dry-run are handled by the CLI; run 'mpdfu {verb} --help')",
        flag_name(token)
    ))
}

fn parse_usize(verb: &str, flag: &str, value: &str) -> Result<usize> {
    value.parse().map_err(|_| {
        MpdfuError::usage(format!(
            "{verb}: {flag} expects a whole number, got '{value}'"
        ))
    })
}

fn parse_u64(verb: &str, flag: &str, value: &str) -> Result<u64> {
    value.parse().map_err(|_| {
        MpdfuError::usage(format!(
            "{verb}: {flag} expects a whole number, got '{value}'"
        ))
    })
}

fn parse_degrees(verb: &str, value: &str) -> Result<i32> {
    let degrees: i32 = value.parse().map_err(|_| {
        MpdfuError::usage(format!(
            "{verb}: --angle expects a whole number of degrees, got '{value}'"
        ))
    })?;
    if degrees % 90 != 0 {
        return Err(MpdfuError::usage(format!(
            "{verb}: --angle must be a multiple of 90 (0, 90, 180, 270), got {degrees}"
        )));
    }
    Ok(degrees)
}

fn parse_size(verb: &str, flag: &str, text: &str) -> Result<u64> {
    let upper = text.trim().to_ascii_uppercase();
    let (number, multiplier) = if let Some(prefix) = upper.strip_suffix("KIB") {
        (prefix, 1024u64)
    } else if let Some(prefix) = upper.strip_suffix("KB") {
        (prefix, 1024u64)
    } else if let Some(prefix) = upper.strip_suffix("MIB") {
        (prefix, 1024 * 1024)
    } else if let Some(prefix) = upper.strip_suffix("MB") {
        (prefix, 1024 * 1024)
    } else if let Some(prefix) = upper.strip_suffix('B') {
        (prefix, 1)
    } else {
        (upper.as_str(), 1)
    };
    let base = parse_u64(verb, flag, number.trim())?;
    let bytes = base
        .checked_mul(multiplier)
        .ok_or_else(|| MpdfuError::usage(format!("{verb}: {flag} value '{text}' is too large")))?;
    if bytes == 0 {
        return Err(MpdfuError::usage(format!(
            "{verb}: {flag} requires a positive size"
        )));
    }
    Ok(bytes)
}

fn parse_page_size(verb: &str, text: &str) -> Result<PageSize> {
    match text.trim() {
        "letter" | "LETTER" => return Ok(PageSize::LETTER),
        "a4" | "A4" => return Ok(PageSize::A4),
        _ => {}
    }
    let (width, height) = text.split_once(['x', 'X']).ok_or_else(|| {
        MpdfuError::usage(format!(
            "{verb}: --blank-size expects 'letter', 'a4', or WIDTHxHEIGHT in points, got '{text}'"
        ))
    })?;
    let width: f64 = width
        .trim()
        .parse()
        .map_err(|_| MpdfuError::usage(format!("{verb}: invalid blank page width '{width}'")))?;
    let height: f64 = height
        .trim()
        .parse()
        .map_err(|_| MpdfuError::usage(format!("{verb}: invalid blank page height '{height}'")))?;
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(MpdfuError::usage(format!(
            "{verb}: blank page size must be finite and positive"
        )));
    }
    Ok(PageSize {
        width_points: width,
        height_points: height,
    })
}

fn parse_outline_policy(value: &str) -> Result<OutlinePolicy> {
    match value {
        "keep" => Ok(OutlinePolicy::Keep),
        "drop" => Ok(OutlinePolicy::Drop),
        "prefix" => Ok(OutlinePolicy::Prefix),
        other => Err(MpdfuError::usage(format!(
            "merge: --outlines expects keep, drop, or prefix, got '{other}'"
        ))),
    }
}

fn parse_form_policy(value: &str) -> Result<FormCollisionPolicy> {
    match value {
        "rename" => Ok(FormCollisionPolicy::Rename),
        "drop" => Ok(FormCollisionPolicy::Drop),
        "fail" => Ok(FormCollisionPolicy::Fail),
        other => Err(MpdfuError::usage(format!(
            "merge: --form-collisions expects rename, drop, or fail, got '{other}'"
        ))),
    }
}

fn parse_rotation_mode(verb: &str, value: &str) -> Result<RotationMode> {
    match value {
        "absolute" => Ok(RotationMode::Absolute),
        "delta" => Ok(RotationMode::Delta),
        other => Err(MpdfuError::usage(format!(
            "{verb}: --mode expects absolute or delta, got '{other}'"
        ))),
    }
}

/// Attach `--pages` to the most recent input (shared by merge/mix/rotate).
fn apply_pages_flag(inputs: &mut [InputSpec], verb: &str, value: String) -> Result<()> {
    match inputs.last_mut() {
        Some(input) => {
            input.pages = Some(value);
            Ok(())
        }
        None => Err(MpdfuError::usage(format!(
            "{verb}: --pages must follow the input file it applies to"
        ))),
    }
}

fn run_task(task: &PageTask, context: &OperationContext) -> Result<CommandOutcome> {
    let mut observer = NoopObserver;
    execute_task(task, context, &mut observer)
}

// ---------------------------------------------------------------------------
// inspect
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// merge
// ---------------------------------------------------------------------------

/// `merge` handler.
///
/// # Errors
/// Usage for bad flags or ranges, and the shared taxonomy for input,
/// password, unsupported, and output-collision failures.
pub fn merge(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut options = MergeOptions::default();
    let mut tokens = Tokens::new(&invocation.args);
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(InputSpec::new(token.text));
            continue;
        }
        match flag_name(&token) {
            "--pages" => {
                let value = tokens.value(&token, "--pages")?;
                apply_pages_flag(&mut inputs, "merge", value)?;
            }
            "--blank-pages" => {
                let value = tokens.value(&token, "--blank-pages")?;
                let count = parse_usize("merge", "--blank-pages", &value)?;
                if count == 0 {
                    return Err(MpdfuError::usage(
                        "merge: --blank-pages requires a count of at least 1",
                    ));
                }
                options.blanks.push(BlankInsertion {
                    before_input: inputs.len(),
                    count,
                    size: None,
                });
            }
            "--blank-size" => {
                let value = tokens.value(&token, "--blank-size")?;
                options.blank_size = Some(parse_page_size("merge", &value)?);
            }
            "--out" => options.output_stem = Some(tokens.value(&token, "--out")?),
            "--outlines" => {
                let value = tokens.value(&token, "--outlines")?;
                options.outlines = parse_outline_policy(&value)?;
            }
            "--form-collisions" => {
                let value = tokens.value(&token, "--form-collisions")?;
                options.forms = parse_form_policy(&value)?;
            }
            _ => return Err(unknown_option("merge", &token)),
        }
    }
    run_task(
        &PageTask::new(inputs, ToolOptions::Merge(options)),
        &invocation.context,
    )
}

// ---------------------------------------------------------------------------
// split
// ---------------------------------------------------------------------------

/// `split` handler.
///
/// # Errors
/// Usage for bad flags, modes, or ranges (including an invalid bookmark
/// regular expression), and the shared taxonomy for the rest.
pub fn split(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut at: Option<String> = None;
    let mut every: Option<usize> = None;
    let mut target: Option<u64> = None;
    let mut bookmark_level: Option<u32> = None;
    let mut bookmark_regex: Option<String> = None;
    let mut output_stem: Option<String> = None;
    let mut tokens = Tokens::new(&invocation.args);
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(InputSpec::new(token.text));
            continue;
        }
        match flag_name(&token) {
            "--at" => at = Some(tokens.value(&token, "--at")?),
            "--every" => {
                let value = tokens.value(&token, "--every")?;
                every = Some(parse_usize("split", "--every", &value)?);
            }
            "--target-size" => {
                let value = tokens.value(&token, "--target-size")?;
                target = Some(parse_size("split", "--target-size", &value)?);
            }
            "--bookmark-level" => {
                let value = tokens.value(&token, "--bookmark-level")?;
                let level = parse_usize("split", "--bookmark-level", &value)?;
                bookmark_level = Some(
                    u32::try_from(level)
                        .map_err(|_| MpdfuError::usage("split: --bookmark-level is too large"))?,
                );
            }
            "--bookmark-regex" => {
                bookmark_regex = Some(tokens.value(&token, "--bookmark-regex")?);
            }
            "--out" => output_stem = Some(tokens.value(&token, "--out")?),
            _ => return Err(unknown_option("split", &token)),
        }
    }
    let modes = usize::from(at.is_some())
        + usize::from(every.is_some())
        + usize::from(target.is_some())
        + usize::from(bookmark_level.is_some());
    if modes != 1 {
        return Err(MpdfuError::usage(
            "split needs exactly one mode: --at <PAGES>, --every <N>, --target-size <SIZE>, or --bookmark-level <N>",
        ));
    }
    if bookmark_regex.is_some() && bookmark_level.is_none() {
        return Err(MpdfuError::usage(
            "split: --bookmark-regex requires --bookmark-level",
        ));
    }
    let mode = if let Some(pages) = at {
        SplitMode::At { pages }
    } else if let Some(pages) = every {
        SplitMode::Every { pages }
    } else if let Some(bytes) = target {
        SplitMode::TargetSize { bytes }
    } else if let Some(level) = bookmark_level {
        SplitMode::Bookmarks {
            level,
            pattern: bookmark_regex,
        }
    } else {
        return Err(MpdfuError::usage(
            "split needs exactly one mode: --at, --every, --target-size, or --bookmark-level",
        ));
    };
    run_task(
        &PageTask::new(
            inputs,
            ToolOptions::Split(SplitOptions { output_stem, mode }),
        ),
        &invocation.context,
    )
}

// ---------------------------------------------------------------------------
// extract
// ---------------------------------------------------------------------------

/// `extract` handler.
///
/// # Errors
/// Usage for bad flags or ranges, and the shared taxonomy for the rest.
pub fn extract(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut pages: Option<String> = None;
    let mut separate = false;
    let mut output_stem: Option<String> = None;
    let mut tokens = Tokens::new(&invocation.args);
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(InputSpec::new(token.text));
            continue;
        }
        match flag_name(&token) {
            "--pages" => pages = Some(tokens.value(&token, "--pages")?),
            "--separate" => separate = true,
            "--out" => output_stem = Some(tokens.value(&token, "--out")?),
            _ => return Err(unknown_option("extract", &token)),
        }
    }
    let Some(pages) = pages else {
        return Err(MpdfuError::usage(
            "extract requires --pages <RANGE> (for example --pages 1-3,7)",
        ));
    };
    run_task(
        &PageTask::new(
            inputs,
            ToolOptions::Extract(ExtractOptions {
                output_stem,
                pages,
                separate,
            }),
        ),
        &invocation.context,
    )
}

// ---------------------------------------------------------------------------
// rotate
// ---------------------------------------------------------------------------

/// `rotate` handler.
///
/// # Errors
/// Usage for bad flags or ranges, and the shared taxonomy for the rest.
pub fn rotate(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut angle: Option<i32> = None;
    let mut mode = RotationMode::Absolute;
    let mut tokens = Tokens::new(&invocation.args);
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(InputSpec::new(token.text));
            continue;
        }
        match flag_name(&token) {
            "--pages" => {
                let value = tokens.value(&token, "--pages")?;
                apply_pages_flag(&mut inputs, "rotate", value)?;
            }
            "--angle" => {
                let value = tokens.value(&token, "--angle")?;
                angle = Some(parse_degrees("rotate", &value)?);
            }
            "--mode" => {
                let value = tokens.value(&token, "--mode")?;
                mode = parse_rotation_mode("rotate", &value)?;
            }
            _ => return Err(unknown_option("rotate", &token)),
        }
    }
    let Some(angle) = angle else {
        return Err(MpdfuError::usage(
            "rotate requires --angle <DEGREES> (a multiple of 90)",
        ));
    };
    run_task(
        &PageTask::new(inputs, ToolOptions::Rotate(RotateOptions { angle, mode })),
        &invocation.context,
    )
}

// ---------------------------------------------------------------------------
// mix
// ---------------------------------------------------------------------------

/// `mix` handler.
///
/// # Errors
/// Usage for bad flags or ranges, and the shared taxonomy for the rest.
pub fn mix(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut options = MixOptions::default();
    let mut tokens = Tokens::new(&invocation.args);
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(InputSpec::new(token.text));
            continue;
        }
        match flag_name(&token) {
            "--pages" => {
                let value = tokens.value(&token, "--pages")?;
                apply_pages_flag(&mut inputs, "mix", value)?;
            }
            "--reverse" => options.reverse = true,
            "--out" => options.output_stem = Some(tokens.value(&token, "--out")?),
            _ => return Err(unknown_option("mix", &token)),
        }
    }
    run_task(
        &PageTask::new(inputs, ToolOptions::Mix(options)),
        &invocation.context,
    )
}

// ---------------------------------------------------------------------------
// inspect human report
// ---------------------------------------------------------------------------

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

    fn invocation(verb: &str, args: &[&str]) -> CommandInvocation {
        CommandInvocation::new(
            verb,
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            OperationContext::new(),
        )
    }

    #[test]
    fn every_verb_requires_its_inputs() {
        for verb in ["merge", "split", "extract", "rotate", "mix"] {
            let err = dispatch_err(&invocation(verb, &[]));
            assert_eq!(err.exit_code(), 2, "verb {verb}");
        }
    }

    #[test]
    fn verb_flags_are_validated_as_usage_errors() {
        for (verb, args) in [
            ("merge", vec!["a.pdf", "--pages"]),
            ("merge", vec!["a.pdf", "--bogus"]),
            ("merge", vec!["a.pdf", "--outlines", "sideways"]),
            ("merge", vec!["a.pdf", "--form-collisions", "explode"]),
            ("merge", vec!["--pages", "1-2", "a.pdf"]),
            ("split", vec!["a.pdf"]),
            ("split", vec!["a.pdf", "--at", "1", "--every", "2"]),
            ("split", vec!["a.pdf", "--bookmark-regex", "x"]),
            ("extract", vec!["a.pdf"]),
            ("rotate", vec!["a.pdf"]),
            ("rotate", vec!["a.pdf", "--angle", "45"]),
            ("mix", vec!["a.pdf"]),
        ] {
            let err = dispatch_err(&invocation(verb, &args));
            assert_eq!(err.exit_code(), 2, "{verb} {args:?}: {err}");
        }
    }

    #[test]
    fn unknown_pages_command_is_usage() {
        let err = dispatch_err(&invocation("bogus", &[]));
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn inspect_requires_exactly_one_input() {
        for args in [Vec::new(), vec!["a.pdf".to_owned(), "b.pdf".to_owned()]] {
            let invocation = CommandInvocation::new("inspect", args, OperationContext::new());
            let err = dispatch_err(&invocation);
            assert_eq!(err.exit_code(), 2);
        }
        let err = dispatch_err(&invocation("inspect", &["--bogus"]));
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn inspect_treats_tokens_after_the_terminator_as_paths() {
        // `--weird.pdf` after `--` is a path (missing here), not an
        // unknown option, so the engine reports exit 3 rather than 2.
        let err = dispatch_err(&invocation("inspect", &["--", "--weird.pdf"]));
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
