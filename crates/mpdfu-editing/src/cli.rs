//! CLI handler module for the editing verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here. Global flags (`--json`, `--out-dir`, `--overwrite`,
//! `--dry-run`, `--yes`, `--quiet`, `--verbose`, `--deterministic`,
//! `--password`, `--password-stdin`) are already removed by the frontend;
//! this module parses the remaining verb arguments, builds the same
//! [`InsertJob`] the GUI uses, runs it through
//! [`crate::insert::ops::execute_job`], and returns a [`CommandOutcome`]
//! (never printing).
//!
//! Implemented verbs: `watermark`, `header-footer`, `page-numbers`,
//! `insert`, `flatten`, `compress`, and `redact`. The two editing jobs share
//! their executors with the GUI; this module only parses arguments and
//! renders the resulting [`CommandOutcome`].

use std::path::PathBuf;

use mpdfu_engine::{
    CompressionProfile, LinkHighlight, RedactionRect, StandardFont, TextPlacement, TextPreset,
};
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};
use serde_json::json;

use crate::compress::{CompressJob, NoopCompressObserver, execute_compress};
use crate::insert::controller::{color_text, parse_color, parse_region, region_text};
use crate::insert::model::{
    FlattenSettings, HeaderFooterSettings, InsertImageSettings, InsertJob, InsertLinkSettings,
    InsertOperation, InsertPagesSettings, InsertPosition, NoopInsertObserver, PageNumberSettings,
    TextAlignment, WatermarkSettings,
};
use crate::insert::ops::execute_job;
use crate::insert::presets::InsertPresets;
use crate::redact::{NoopRedactObserver, RedactJob, execute_redact};

/// Dispatch one editing invocation to its verb handler.
///
/// # Errors
/// Usage errors for malformed arguments and the shared runtime taxonomy
/// for document failures.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "watermark" => watermark(invocation),
        "header-footer" => header_footer(invocation),
        "page-numbers" => page_numbers(invocation),
        "insert" => insert(invocation),
        "flatten" => flatten(invocation),
        "compress" => compress(invocation),
        "redact" => redact_cmd(invocation),
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the editing domain"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "compress",
        usage: "<INPUT> [--profile screen|ebook|printer|custom] [--dpi <N>] \
                [--quality <1..100>] [--out <PATH>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "redact",
        usage: "<INPUT> (--rect PAGE,X,Y,W,H | --page <N> --rect X,Y,W,H)... \
                [--dpi <24..600>] [--yes] [--out <PATH>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "watermark",
        usage: "<INPUT>... (--text <TEXT> | --image <FILE>) [--pages <RANGE>] \
                [--position <PRESET>] [--x <N> --y <N>] [--size <N>] [--opacity <0..1>] \
                [--rotation <DEG>] [--font <NAME>] [--color R,G,B] [--scale <0..1>] \
                [--flatten] [--out <PATH>] [--preset <NAME>] [--save-preset <NAME>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "header-footer",
        usage: "<INPUT>... [--header <TEXT>] [--footer <TEXT>] [--pages <RANGE>] \
                [--align left|center|right] [--font <NAME>] [--size <N>] [--color R,G,B] \
                [--margin-top <N>] [--margin-bottom <N>] [--margin-left <N>] \
                [--margin-right <N>] [--flatten] [--out <PATH>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "page-numbers",
        usage: "<INPUT>... [--format <TEXT>] [--start <N>] [--position <PRESET>] \
                [--pages <RANGE>] [--font <NAME>] [--size <N>] [--color R,G,B] \
                [--flatten] [--out <PATH>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "insert",
        usage: "<SUBCOMMAND> [ARGS]... (pages | image | link | help; run 'mpdfu insert help')",
        handler: dispatch,
    },
    VerbHandler {
        verb: "flatten",
        usage: "<INPUT>... [--forms on|off] [--annotations on|off] [--links on|off] \
                [--out <PATH>]",
        handler: dispatch,
    },
];

// ---------------------------------------------------------------------------
// Argument cursor
// ---------------------------------------------------------------------------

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

    /// Value of a flag: attached (`--flag=value`) or the next token.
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

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

// ---------------------------------------------------------------------------
// Value parsers
// ---------------------------------------------------------------------------

fn parse_font(text: &str) -> Result<StandardFont> {
    StandardFont::parse(text).ok_or_else(|| {
        usage(format!(
            "unknown font '{text}'; use helvetica, helvetica-bold, helvetica-oblique, times, times-bold, times-italic, courier, or courier-bold"
        ))
    })
}

fn parse_position(text: &str) -> Result<TextPreset> {
    TextPreset::parse(text).ok_or_else(|| {
        usage(format!(
            "unknown position '{text}'; use top-left, top-center, top-right, middle-left, center, middle-right, bottom-left, bottom-center, or bottom-right"
        ))
    })
}

fn parse_alignment(text: &str) -> Result<TextAlignment> {
    TextAlignment::parse(text).ok_or_else(|| {
        usage(format!(
            "unknown alignment '{text}'; use left, center, or right"
        ))
    })
}

fn parse_highlight(text: &str) -> Result<LinkHighlight> {
    LinkHighlight::parse(text).ok_or_else(|| {
        usage(format!(
            "unknown highlight '{text}'; use none, invert, outline, or push"
        ))
    })
}

fn parse_on_off(flag: &str, text: &str) -> Result<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        other => Err(usage(format!("{flag} expects on or off, got '{other}'"))),
    }
}

fn parse_f64(text: &str, name: &str) -> Result<f64> {
    let value: f64 = text
        .parse()
        .map_err(|_| usage(format!("{name} must be a number, got '{text}'")))?;
    if !value.is_finite() {
        return Err(usage(format!("{name} must be a finite number")));
    }
    Ok(value)
}

fn parse_u32(text: &str, name: &str) -> Result<u32> {
    text.parse()
        .map_err(|_| usage(format!("{name} must be a whole number, got '{text}'")))
}

fn parse_opacity(text: &str) -> Result<f64> {
    let value = parse_f64(text, "opacity")?;
    if !(0.0..=1.0).contains(&value) {
        return Err(usage("opacity must be between 0 and 1"));
    }
    Ok(value)
}

fn parse_scale(text: &str) -> Result<f64> {
    let value = parse_f64(text, "scale")?;
    if !(0.05..=1.0).contains(&value) {
        return Err(usage("scale must be between 0.05 and 1"));
    }
    Ok(value)
}

fn parse_optional_range(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn inputs_from(positionals: &[String], verb: &str) -> Result<Vec<PathBuf>> {
    if positionals.is_empty() {
        return Err(usage(format!(
            "{verb} needs at least one input document: mpdfu {verb} <INPUT>..."
        )));
    }
    Ok(positionals.iter().map(PathBuf::from).collect())
}

// ---------------------------------------------------------------------------
// Shared options
// ---------------------------------------------------------------------------

/// Options every Insert verb accepts.
#[derive(Default)]
struct CommonOptions {
    output: Option<PathBuf>,
    flatten: bool,
    preset: Option<String>,
    save_preset: Option<String>,
    config_dir: Option<PathBuf>,
}

/// Try to consume one common flag; `false` when the flag is verb-specific.
fn parse_common_flag(
    flag: &str,
    token: &Token,
    tokens: &mut Tokens<'_>,
    common: &mut CommonOptions,
) -> Result<bool> {
    match flag {
        "--out" => common.output = Some(PathBuf::from(tokens.value(token, "--out")?)),
        "--flatten" => common.flatten = true,
        "--preset" => common.preset = Some(tokens.value(token, "--preset")?),
        "--save-preset" => common.save_preset = Some(tokens.value(token, "--save-preset")?),
        "--config-dir" => {
            common.config_dir = Some(PathBuf::from(tokens.value(token, "--config-dir")?));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn preset_store(common: &CommonOptions) -> InsertPresets {
    match &common.config_dir {
        Some(dir) => InsertPresets::new(dir.clone()),
        None => InsertPresets::from_env(),
    }
}

/// Load `--preset` (when given) as the starting settings.
fn load_preset(common: &CommonOptions) -> Result<Option<InsertOperation>> {
    let Some(name) = &common.preset else {
        return Ok(None);
    };
    preset_store(common).load(name)?.map_or_else(
        || {
            Err(MpdfuError::usage(format!(
                "no preset named '{name}' exists; save one with --save-preset first"
            )))
        },
        |operation| Ok(Some(operation)),
    )
}

/// Run one job, then apply preset/history bookkeeping.
fn run_job(
    job: &InsertJob,
    invocation: &CommandInvocation,
    common: &CommonOptions,
    mut extra_warnings: Vec<String>,
) -> Result<CommandOutcome> {
    job.validate()?;
    let mut observer = NoopInsertObserver;
    let outcome = execute_job(job, &invocation.context, &mut observer)?;
    let dry_run = invocation.context.dry_run;
    if let Some(name) = &common.save_preset {
        if dry_run {
            extra_warnings.push(format!(
                "preset '{name}' was not saved: --dry-run writes nothing"
            ));
        } else {
            preset_store(common).save(name, &job.operation)?;
        }
    }
    if !dry_run {
        // Recent settings are best effort: a read-only config directory must
        // not fail a document operation that already succeeded.
        if preset_store(common).record_recent(&job.operation).is_err() {
            extra_warnings.push(
                "recent settings could not be recorded (the configuration directory is not writable)"
                    .to_owned(),
            );
        }
    }
    let mut command_outcome = outcome.into_command_outcome()?;
    command_outcome.warnings.extend(extra_warnings);
    Ok(command_outcome)
}

// ---------------------------------------------------------------------------
// compress
// ---------------------------------------------------------------------------

fn parse_quality(text: &str) -> Result<u8> {
    text.trim()
        .parse::<u8>()
        .map_err(|_| usage("compress: --quality must be an integer between 10 and 100"))
}

fn parse_rect_number(text: &str, what: &str) -> Result<f64> {
    text.trim()
        .parse::<f64>()
        .map_err(|_| usage(format!("redact: {what} must be a finite number in points")))
}

fn compress(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let mut input: Option<String> = None;
    let mut profile = CompressionProfile::Screen;
    let mut dpi: Option<u32> = None;
    let mut quality: Option<u8> = None;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            if input.is_some() {
                return Err(usage(
                    "compress: exactly one input document is supported (use 'batch' for many)",
                ));
            }
            input = Some(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--profile" => {
                profile = CompressionProfile::parse(&tokens.value(&token, "--profile")?)?;
            }
            "--dpi" => dpi = Some(parse_u32(&tokens.value(&token, "--dpi")?, "dpi")?),
            "--quality" => quality = Some(parse_quality(&tokens.value(&token, "--quality")?)?),
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("compress", &token)),
        }
    }
    let input = input.ok_or_else(|| usage("compress: an input document is required"))?;
    if matches!(profile, CompressionProfile::Custom { .. }) {
        let dpi = dpi.ok_or_else(|| usage("compress: custom profile requires --dpi"))?;
        let quality =
            quality.ok_or_else(|| usage("compress: custom profile requires --quality"))?;
        profile = CompressionProfile::custom(dpi, quality)?;
    } else if dpi.is_some() || quality.is_some() {
        return Err(usage(
            "compress: --dpi and --quality are only valid with --profile custom",
        ));
    }
    let mut job = CompressJob::new(PathBuf::from(input), profile);
    job.password = invocation.context.password_text();
    job.output = output;
    let mut observer = NoopCompressObserver;
    Ok(execute_compress(&job, &invocation.context, &mut observer)?.to_command_outcome())
}

// ---------------------------------------------------------------------------
// redact
// ---------------------------------------------------------------------------

fn redact_cmd(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let mut input: Option<String> = None;
    let mut rects: Vec<RedactionRect> = Vec::new();
    let mut current_page: Option<u32> = None;
    let mut dpi = 240.0;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            if input.is_some() {
                return Err(usage(
                    "redact: exactly one input document is supported (use 'batch' for many)",
                ));
            }
            input = Some(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--page" => current_page = Some(parse_u32(&tokens.value(&token, "--page")?, "page")?),
            "--dpi" => dpi = parse_f64(&tokens.value(&token, "--dpi")?, "dpi")?,
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            "--rect" => {
                let value = tokens.value(&token, "--rect")?;
                let parts: Vec<&str> = value.split(',').map(str::trim).collect();
                let rect = match parts.len() {
                    5 => {
                        let page = parse_u32(parts[0], "page")?;
                        RedactionRect::new(
                            page,
                            parse_rect_number(parts[1], "x")?,
                            parse_rect_number(parts[2], "y")?,
                            parse_rect_number(parts[3], "width")?,
                            parse_rect_number(parts[4], "height")?,
                        )?
                    }
                    4 => {
                        let page = current_page.ok_or_else(|| {
                            usage("redact: --page must precede a four-value --rect")
                        })?;
                        RedactionRect::new(
                            page,
                            parse_rect_number(parts[0], "x")?,
                            parse_rect_number(parts[1], "y")?,
                            parse_rect_number(parts[2], "width")?,
                            parse_rect_number(parts[3], "height")?,
                        )?
                    }
                    _ => {
                        return Err(usage(
                            "redact: --rect must be PAGE,X,Y,W,H or X,Y,W,H after --page",
                        ));
                    }
                };
                rects.push(rect);
            }
            _ => return Err(unknown_option("redact", &token)),
        }
    }
    let input = input.ok_or_else(|| usage("redact: an input document is required"))?;
    let mut job = RedactJob::new(PathBuf::from(input), rects);
    job.password = invocation.context.password_text();
    job.dpi = dpi;
    job.output = output;
    job.confirmed = invocation.context.yes;
    let mut observer = NoopRedactObserver;
    Ok(execute_redact(&job, &invocation.context, &mut observer)?.to_command_outcome())
}

// ---------------------------------------------------------------------------
// watermark
// ---------------------------------------------------------------------------

fn watermark(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let mut x: Option<f64> = None;
    let mut y: Option<f64> = None;
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::Watermark(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not watermark settings",
                other.tool().as_str()
            )));
        }
        None => WatermarkSettings::default(),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, &mut tokens, &mut common)? {
            continue;
        }
        match flag {
            "--text" => settings.text = Some(tokens.value(&token, "--text")?),
            "--image" => settings.image = Some(PathBuf::from(tokens.value(&token, "--image")?)),
            "--pages" => settings.pages = parse_optional_range(&tokens.value(&token, "--pages")?),
            "--position" => {
                settings.placement =
                    TextPlacement::Preset(parse_position(&tokens.value(&token, "--position")?)?);
            }
            "--x" => x = Some(parse_f64(&tokens.value(&token, "--x")?, "x")?),
            "--y" => y = Some(parse_f64(&tokens.value(&token, "--y")?, "y")?),
            "--size" => settings.font_size = parse_f64(&tokens.value(&token, "--size")?, "size")?,
            "--opacity" => settings.opacity = parse_opacity(&tokens.value(&token, "--opacity")?)?,
            "--rotation" => {
                settings.rotation_degrees =
                    parse_f64(&tokens.value(&token, "--rotation")?, "rotation")?;
            }
            "--font" => settings.font = parse_font(&tokens.value(&token, "--font")?)?,
            "--color" => settings.color = parse_color(&tokens.value(&token, "--color")?, "colour")?,
            "--scale" => settings.image_scale = parse_scale(&tokens.value(&token, "--scale")?)?,
            _ => return Err(unknown_option("watermark", &token)),
        }
    }
    match (x, y) {
        (Some(x), Some(y)) => settings.placement = TextPlacement::Absolute { x, y },
        (None, None) => {}
        _ => return Err(usage("watermark: --x and --y must be given together")),
    }
    let inputs = inputs_from(&inputs, "watermark")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::Watermark(settings));
    job.output.clone_from(&common.output);
    job.flatten = common.flatten;
    run_job(&job, invocation, &common, Vec::new())
}

/// Pre-scan for `--preset`/`--config-dir` so a preset can seed the settings
/// before the main flag loop applies explicit overrides.
fn prescan_config(args: &[String]) -> Result<CommonOptions> {
    let mut common = CommonOptions::default();
    let mut index = 0_usize;
    while index < args.len() {
        let text = &args[index];
        let (flag, attached) = match text.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (text.as_str(), None),
        };
        let takes_value = matches!(flag, "--preset" | "--config-dir");
        if takes_value {
            let value = if let Some(value) = attached {
                value
            } else {
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or_else(|| usage(format!("option '{flag}' requires a value")))?
            };
            match flag {
                "--preset" => common.preset = Some(value),
                "--config-dir" => common.config_dir = Some(PathBuf::from(value)),
                _ => {}
            }
        }
        index += 1;
    }
    Ok(common)
}

// ---------------------------------------------------------------------------
// header-footer
// ---------------------------------------------------------------------------

fn header_footer(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::HeaderFooter(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not header-footer settings",
                other.tool().as_str()
            )));
        }
        None => HeaderFooterSettings::default(),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, &mut tokens, &mut common)? {
            continue;
        }
        match flag {
            "--header" => settings.header = Some(tokens.value(&token, "--header")?),
            "--footer" => settings.footer = Some(tokens.value(&token, "--footer")?),
            "--pages" => settings.pages = parse_optional_range(&tokens.value(&token, "--pages")?),
            "--align" => {
                settings.alignment = parse_alignment(&tokens.value(&token, "--align")?)?;
            }
            "--font" => settings.font = parse_font(&tokens.value(&token, "--font")?)?,
            "--size" => settings.font_size = parse_f64(&tokens.value(&token, "--size")?, "size")?,
            "--color" => settings.color = parse_color(&tokens.value(&token, "--color")?, "colour")?,
            "--margin-top" => {
                settings.margin_top = parse_f64(&tokens.value(&token, "--margin-top")?, "margin")?;
            }
            "--margin-bottom" => {
                settings.margin_bottom =
                    parse_f64(&tokens.value(&token, "--margin-bottom")?, "margin")?;
            }
            "--margin-left" => {
                settings.margin_left =
                    parse_f64(&tokens.value(&token, "--margin-left")?, "margin")?;
            }
            "--margin-right" => {
                settings.margin_right =
                    parse_f64(&tokens.value(&token, "--margin-right")?, "margin")?;
            }
            _ => return Err(unknown_option("header-footer", &token)),
        }
    }
    let inputs = inputs_from(&inputs, "header-footer")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::HeaderFooter(settings));
    job.output.clone_from(&common.output);
    job.flatten = common.flatten;
    run_job(&job, invocation, &common, Vec::new())
}

// ---------------------------------------------------------------------------
// page-numbers
// ---------------------------------------------------------------------------

fn page_numbers(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::PageNumbers(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not page-number settings",
                other.tool().as_str()
            )));
        }
        None => PageNumberSettings::default(),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, &mut tokens, &mut common)? {
            continue;
        }
        match flag {
            "--format" => settings.format = tokens.value(&token, "--format")?,
            "--start" => settings.start = parse_u32(&tokens.value(&token, "--start")?, "start")?,
            "--position" => {
                settings.position = parse_position(&tokens.value(&token, "--position")?)?;
            }
            "--pages" => settings.pages = parse_optional_range(&tokens.value(&token, "--pages")?),
            "--font" => settings.font = parse_font(&tokens.value(&token, "--font")?)?,
            "--size" => settings.font_size = parse_f64(&tokens.value(&token, "--size")?, "size")?,
            "--color" => settings.color = parse_color(&tokens.value(&token, "--color")?, "colour")?,
            _ => return Err(unknown_option("page-numbers", &token)),
        }
    }
    let inputs = inputs_from(&inputs, "page-numbers")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::PageNumbers(settings));
    job.output.clone_from(&common.output);
    job.flatten = common.flatten;
    run_job(&job, invocation, &common, Vec::new())
}

// ---------------------------------------------------------------------------
// insert
// ---------------------------------------------------------------------------

fn insert(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let Some(first) = tokens.next_token() else {
        return Err(usage(
            "insert needs a subcommand: pages, image, or link (run 'mpdfu insert help')",
        ));
    };
    match first.text.as_str() {
        "pages" => insert_pages(&mut tokens, invocation),
        "image" => insert_image(&mut tokens, invocation),
        "link" => insert_link(&mut tokens, invocation),
        "help" => insert_help(&mut tokens),
        other => Err(usage(format!(
            "unknown insert subcommand '{other}'; run 'mpdfu insert help' for the list"
        ))),
    }
}

fn insert_pages(tokens: &mut Tokens<'_>, invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::InsertPages(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not insert-pages settings",
                other.tool().as_str()
            )));
        }
        None => InsertPagesSettings::new(PathBuf::new()),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, tokens, &mut common)? {
            continue;
        }
        match flag {
            "--source" => settings.source = PathBuf::from(tokens.value(&token, "--source")?),
            "--source-pages" => {
                settings.source_pages =
                    parse_optional_range(&tokens.value(&token, "--source-pages")?);
            }
            "--position" => {
                let value = tokens.value(&token, "--position")?;
                settings.position = InsertPosition::parse(&value).ok_or_else(|| {
                    usage(format!(
                        "insert pages: --position expects start, end, or after:<N>, got '{value}'"
                    ))
                })?;
            }
            _ => return Err(unknown_option("insert pages", &token)),
        }
    }
    if settings.source.as_os_str().is_empty() {
        return Err(usage("insert pages needs --source <PDF>"));
    }
    let inputs = inputs_from(&inputs, "insert pages")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::InsertPages(settings));
    job.output.clone_from(&common.output);
    job.flatten = common.flatten;
    run_job(&job, invocation, &common, Vec::new())
}

fn insert_image(tokens: &mut Tokens<'_>, invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::InsertImage(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not insert-image settings",
                other.tool().as_str()
            )));
        }
        None => InsertImageSettings::default(),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, tokens, &mut common)? {
            continue;
        }
        match flag {
            "--image" => settings.image = PathBuf::from(tokens.value(&token, "--image")?),
            "--pages" => settings.pages = parse_optional_range(&tokens.value(&token, "--pages")?),
            "--rect" => {
                settings.rect = Some(parse_region(&tokens.value(&token, "--rect")?, "rect")?);
            }
            "--position" => {
                settings.placement = parse_position(&tokens.value(&token, "--position")?)?;
            }
            "--width" => {
                settings.width = Some(parse_f64(&tokens.value(&token, "--width")?, "width")?);
            }
            "--height" => {
                settings.height = Some(parse_f64(&tokens.value(&token, "--height")?, "height")?);
            }
            "--opacity" => settings.opacity = parse_opacity(&tokens.value(&token, "--opacity")?)?,
            _ => return Err(unknown_option("insert image", &token)),
        }
    }
    if settings.image.as_os_str().is_empty() {
        return Err(usage("insert image needs --image <FILE>"));
    }
    let inputs = inputs_from(&inputs, "insert image")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::InsertImage(settings));
    job.output.clone_from(&common.output);
    job.flatten = common.flatten;
    run_job(&job, invocation, &common, Vec::new())
}

fn insert_link(tokens: &mut Tokens<'_>, invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::InsertLink(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not insert-link settings",
                other.tool().as_str()
            )));
        }
        None => InsertLinkSettings::default(),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, tokens, &mut common)? {
            continue;
        }
        match flag {
            "--url" => settings.url = tokens.value(&token, "--url")?,
            "--pages" => settings.pages = parse_optional_range(&tokens.value(&token, "--pages")?),
            "--region" => {
                settings.region = Some(parse_region(&tokens.value(&token, "--region")?, "region")?);
            }
            "--text" => settings.text = Some(tokens.value(&token, "--text")?),
            "--border-width" => {
                settings.border_width =
                    parse_f64(&tokens.value(&token, "--border-width")?, "border width")?;
            }
            "--border-color" => {
                settings.border_color =
                    parse_color(&tokens.value(&token, "--border-color")?, "border colour")?;
            }
            "--highlight" => {
                settings.highlight = parse_highlight(&tokens.value(&token, "--highlight")?)?;
            }
            _ => return Err(unknown_option("insert link", &token)),
        }
    }
    let inputs = inputs_from(&inputs, "insert link")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::InsertLink(settings));
    job.output.clone_from(&common.output);
    job.flatten = common.flatten;
    run_job(&job, invocation, &common, Vec::new())
}

fn insert_help(tokens: &mut Tokens<'_>) -> Result<CommandOutcome> {
    let topic = tokens.next_token().map(|token| token.text);
    let text = match topic.as_deref() {
        None => INSERT_HELP.to_owned(),
        Some("pages") => sub_help(
            "pages",
            "<INPUT>... --source <PDF> [--source-pages <RANGE>] [--position start|end|after:<N>] [--out <PATH>]",
            "Insert pages from another document at the start, the end, or after page N.",
        ),
        Some("image") => sub_help(
            "image",
            "<INPUT>... --image <FILE> [--pages <RANGE>] [--rect X,Y,W,H | --position <PRESET>] [--width <N>] [--height <N>] [--opacity <0..1>] [--out <PATH>]",
            "Insert a PNG or JPEG image on pages.",
        ),
        Some("link") => sub_help(
            "link",
            "<INPUT>... --url <URL> (--region X,Y,W,H | --text <TEXT>) [--pages <RANGE>] [--border-width <N>] [--border-color R,G,B] [--highlight none|invert|outline|push] [--flatten] [--out <PATH>]",
            "Insert an http/https web link over a region or existing text; it opens only when clicked in a viewer.",
        ),
        Some(other) => {
            return Err(usage(format!(
                "unknown insert help topic '{other}'; run 'mpdfu insert help'"
            )));
        }
    };
    Ok(CommandOutcome::new("insert help").detail(text))
}

fn sub_help(subcommand: &str, usage: &str, about: &str) -> String {
    format!(
        "mpdfu insert {subcommand} - {about}\n\nUsage: mpdfu insert {subcommand} {usage} [GLOBAL FLAGS]\n\nGlobal flags (before or after the command): --json, --out-dir, --overwrite, --dry-run, --yes, --quiet, --verbose, --deterministic, --password, --password-stdin.\n"
    )
}

/// Overview printed by `mpdfu insert help`.
pub const INSERT_HELP: &str = "\
mpdfu insert - insert pages, images, and web links into a document

Usage: mpdfu insert <SUBCOMMAND> [ARGS]... [GLOBAL FLAGS]

Subcommands:
  pages   <INPUT>... --source <PDF> [--source-pages <RANGE>] [--position start|end|after:<N>] [--out <PATH>]
  image   <INPUT>... --image <FILE> [--pages <RANGE>] [--rect X,Y,W,H | --position <PRESET>] [--width <N>] [--height <N>] [--opacity <0..1>] [--out <PATH>]
  link    <INPUT>... --url <URL> (--region X,Y,W,H | --text <TEXT>) [--pages <RANGE>] [--border-width <N>] [--border-color R,G,B] [--highlight none|invert|outline|push] [--flatten] [--out <PATH>]
  help    [SUBCOMMAND]

Default outputs are deterministic: <stem>-insert.pdf. Inputs are never modified.
Links point at http/https targets and open only when clicked in a viewer,
through the operating system's default browser - this software never opens
them itself and makes no network connections.

Run 'mpdfu insert help <SUBCOMMAND>' for one subcommand.
";

// ---------------------------------------------------------------------------
// flatten
// ---------------------------------------------------------------------------

fn flatten(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut tokens = Tokens::new(&invocation.args);
    let mut common = CommonOptions::default();
    let mut inputs: Vec<String> = Vec::new();
    let pre = prescan_config(&invocation.args)?;
    let mut settings = match load_preset(&pre)? {
        Some(InsertOperation::Flatten(settings)) => settings,
        Some(other) => {
            return Err(usage(format!(
                "the preset holds {} settings, not flatten settings",
                other.tool().as_str()
            )));
        }
        None => FlattenSettings::default(),
    };
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        let flag = flag_name(&token);
        if parse_common_flag(flag, &token, &mut tokens, &mut common)? {
            continue;
        }
        match flag {
            "--forms" => {
                settings.forms = parse_on_off("--forms", &tokens.value(&token, "--forms")?)?;
            }
            "--annotations" => {
                settings.annotations =
                    parse_on_off("--annotations", &tokens.value(&token, "--annotations")?)?;
            }
            "--links" => {
                settings.links = parse_on_off("--links", &tokens.value(&token, "--links")?)?;
            }
            _ => return Err(unknown_option("flatten", &token)),
        }
    }
    let inputs = inputs_from(&inputs, "flatten")?;
    let mut job = InsertJob::batch(inputs, InsertOperation::Flatten(settings));
    job.output.clone_from(&common.output);
    job.flatten = false;
    run_job(&job, invocation, &common, Vec::new())
}

/// Settings summary used by tests and GUI-equivalence checks.
#[must_use]
pub fn describe_operation(operation: &InsertOperation) -> serde_json::Value {
    match operation {
        InsertOperation::Watermark(settings) => json!({
            "tool": "watermark",
            "text": settings.text,
            "image": settings.image.as_ref().map(|path| path.display().to_string()),
            "pages": settings.pages,
            "position": settings.placement.as_str(),
            "opacity": settings.opacity,
        }),
        InsertOperation::HeaderFooter(settings) => json!({
            "tool": "header-footer",
            "header": settings.header,
            "footer": settings.footer,
            "alignment": settings.alignment.as_str(),
        }),
        InsertOperation::PageNumbers(settings) => json!({
            "tool": "page-numbers",
            "format": settings.format,
            "start": settings.start,
            "position": settings.position.as_str(),
        }),
        InsertOperation::InsertPages(settings) => json!({
            "tool": "insert-pages",
            "source": settings.source.display().to_string(),
            "source_pages": settings.source_pages,
            "position": settings.position.as_str(),
        }),
        InsertOperation::InsertImage(settings) => json!({
            "tool": "insert-image",
            "image": settings.image.display().to_string(),
            "pages": settings.pages,
            "rect": settings.rect.map(region_text),
            "opacity": settings.opacity,
        }),
        InsertOperation::InsertLink(settings) => json!({
            "tool": "insert-link",
            "url": settings.url,
            "region": settings.region.map(region_text),
            "text": settings.text,
            "border_color": color_text(settings.border_color),
        }),
        InsertOperation::Flatten(settings) => json!({
            "tool": "flatten",
            "forms": settings.forms,
            "annotations": settings.annotations,
            "links": settings.links,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{HANDLERS, dispatch, insert_help};
    use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext};

    fn invocation(verb: &str, args: &[&str]) -> CommandInvocation {
        CommandInvocation::new(
            verb,
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            OperationContext::new(),
        )
    }

    fn dispatch_err(verb: &str, args: &[&str]) -> MpdfuError {
        match dispatch(&invocation(verb, args)) {
            Ok(_) => MpdfuError::internal("dispatch unexpectedly succeeded"),
            Err(err) => err,
        }
    }

    #[test]
    fn handlers_cover_the_editing_verbs() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(
            verbs,
            vec![
                "compress",
                "redact",
                "watermark",
                "header-footer",
                "page-numbers",
                "insert",
                "flatten"
            ]
        );
    }

    #[test]
    fn compress_and_redact_validate_arguments_before_touching_files() {
        for (verb, args) in [
            ("compress", vec![]),
            ("compress", vec!["a.pdf", "--profile", "poster"]),
            ("compress", vec!["a.pdf", "--profile", "custom"]),
            (
                "compress",
                vec!["a.pdf", "--profile", "ebook", "--dpi", "300"],
            ),
            ("compress", vec!["a.pdf", "--bogus"]),
            ("redact", vec![]),
            ("redact", vec!["a.pdf"]),
            ("redact", vec!["a.pdf", "--rect", "1,2,3"]),
            ("redact", vec!["a.pdf", "--rect", "1,2,3,4,5,6"]),
            ("redact", vec!["a.pdf", "--rect", "2,3,4,5"]),
            ("redact", vec!["a.pdf", "--rect", "1,2,3,4", "--bogus"]),
        ] {
            let err = dispatch_err(verb, &args);
            assert_eq!(err.exit_code(), 2, "{verb} {args:?}: {err}");
        }
    }

    #[test]
    fn implemented_verbs_validate_arguments_before_touching_files() {
        for (verb, args) in [
            ("watermark", vec![]),
            ("watermark", vec!["a.pdf"]),
            (
                "watermark",
                vec!["a.pdf", "--text", "x", "--image", "y.png"],
            ),
            ("watermark", vec!["a.pdf", "--text", "x", "--bogus"]),
            ("watermark", vec!["a.pdf", "--text", "x", "--x", "1"]),
            ("header-footer", vec!["a.pdf"]),
            (
                "header-footer",
                vec!["a.pdf", "--header", "x", "--align", "sideways"],
            ),
            ("page-numbers", vec!["a.pdf", "--start", "0"]),
            ("page-numbers", vec!["a.pdf", "--position", "nowhere"]),
            ("insert", vec![]),
            ("insert", vec!["bogus"]),
            ("insert", vec!["pages", "a.pdf"]),
            ("insert", vec!["pages", "a.pdf", "--source"]),
            ("insert", vec!["image", "a.pdf"]),
            (
                "insert",
                vec!["link", "a.pdf", "--url", "https://example.com"],
            ),
            (
                "insert",
                vec![
                    "link",
                    "a.pdf",
                    "--url",
                    "https://example.com",
                    "--region",
                    "1,2",
                ],
            ),
            ("flatten", vec![]),
            ("flatten", vec!["a.pdf", "--forms", "maybe"]),
        ] {
            let err = dispatch_err(verb, &args);
            assert_eq!(err.exit_code(), 2, "{verb} {args:?}: {err}");
        }
    }

    #[test]
    fn missing_inputs_map_to_exit_three() {
        let err = dispatch_err("watermark", &["definitely-missing.pdf", "--text", "x"]);
        assert_eq!(err.exit_code(), 3);
        let err = dispatch_err("flatten", &["definitely-missing.pdf"]);
        assert_eq!(err.exit_code(), 3);
    }

    #[test]
    fn insert_help_lists_every_subcommand() {
        assert!(insert_help(&mut super::Tokens::new(&[])).is_ok());
        let summary = insert_help(&mut super::Tokens::new(&[]))
            .unwrap_or_else(|_| mpdfu_runtime::CommandOutcome::new("unreachable"));
        assert!(summary.detail.contains("pages"));
        assert!(summary.detail.contains("image"));
        assert!(summary.detail.contains("link"));
        let err = match insert_help(&mut super::Tokens::new(&["nope".to_owned()])) {
            Ok(_) => MpdfuError::internal("expected an error"),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 2);
    }
}
