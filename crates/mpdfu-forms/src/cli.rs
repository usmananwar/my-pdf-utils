//! CLI handler module for the `form` verb (domain-owned).
//!
//! Subcommands are parsed here from [`CommandInvocation::args`] (global
//! flags are already removed by the frontend), turned into a
//! [`FormTask`], and executed through [`crate::ops::execute_task`] - the
//! same code the GUI controller uses. Handlers never print; they return a
//! [`CommandOutcome`] whose `detail` is the human report and whose `data`
//! is the JSON result.
//!
//! Run `mpdfu form help` for the subcommand overview or `mpdfu form help
//! <SUBCOMMAND>` for one subcommand.

use std::path::PathBuf;

use mpdfu_engine::{AcroFieldEdit, FieldAlignment, NewAcroField};
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};

use crate::model::{
    DataFormat, FieldSet, FormOperation, FormTask, MismatchPolicy, NoopObserver,
    field_kind_from_name,
};
use crate::ops::execute_task;

/// Dispatch one forms invocation to its subcommand handler.
///
/// # Errors
/// Usage errors for malformed arguments or unknown subcommands, and the
/// shared taxonomy for document/data failures.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    if invocation.verb != "form" {
        return Err(MpdfuError::usage(format!(
            "unknown command '{}' for the forms domain",
            invocation.verb
        )));
    }
    let mut tokens = Tokens::new(&invocation.args);
    let Some(first) = tokens.next_token() else {
        return Err(MpdfuError::usage(
            "form needs a subcommand: inspect, fill, export, import, reset, flatten, create, edit, delete, or tab-order (run 'mpdfu form help')",
        ));
    };
    match first.text.as_str() {
        "inspect" => subcommand_inspect(&mut tokens, invocation),
        "fill" => subcommand_fill(&mut tokens, invocation),
        "export" => subcommand_export(&mut tokens, invocation),
        "import" => subcommand_import(&mut tokens, invocation),
        "reset" => subcommand_reset(&mut tokens, invocation),
        "flatten" => subcommand_flatten(&mut tokens, invocation),
        "create" => subcommand_create(&mut tokens, invocation),
        "edit" => subcommand_edit(&mut tokens, invocation),
        "delete" => subcommand_delete(&mut tokens, invocation),
        "tab-order" => subcommand_tab_order(&mut tokens, invocation),
        "help" => subcommand_help(&mut tokens),
        other => Err(MpdfuError::usage(format!(
            "unknown form subcommand '{other}'; run 'mpdfu form help' for the list"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[VerbHandler {
    verb: "form",
    usage: "<SUBCOMMAND> [ARGS]... (inspect | fill | export | import | reset | \
            flatten | create | edit | delete | tab-order; run 'mpdfu form help')",
    handler: dispatch,
}];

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

fn unknown_option(subcommand: &str, token: &Token) -> MpdfuError {
    MpdfuError::usage(format!(
        "form {subcommand}: unknown option '{}' (global flags such as --json and --dry-run are handled by the CLI; run 'mpdfu form help')",
        flag_name(token)
    ))
}

fn one_input(collected: &[String], subcommand: &str) -> Result<PathBuf> {
    match collected {
        [one] => Ok(PathBuf::from(one)),
        [] => Err(MpdfuError::usage(format!(
            "form {subcommand} needs one input file: mpdfu form {subcommand} <INPUT> ..."
        ))),
        many => Err(MpdfuError::usage(format!(
            "form {subcommand} takes one input file, got {}",
            many.len()
        ))),
    }
}

fn parse_rect(text: &str) -> Result<mpdfu_engine::PageBox> {
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(MpdfuError::usage(
            "--rect expects X,Y,WIDTH,HEIGHT in points (for example 100,600,200,40)",
        ));
    }
    let mut values = [0.0_f64; 4];
    for (slot, part) in values.iter_mut().zip(parts.iter()) {
        *slot = part
            .parse()
            .map_err(|_| MpdfuError::usage(format!("invalid rectangle number '{part}'")))?;
    }
    let [x, y, width, height] = values;
    if ![x, y, width, height].iter().all(|value| value.is_finite()) || width <= 0.0 || height <= 0.0
    {
        return Err(MpdfuError::usage(
            "--rect needs a finite position and a positive width and height",
        ));
    }
    Ok(mpdfu_engine::PageBox {
        x1: x,
        y1: y,
        x2: x + width,
        y2: y + height,
    })
}

fn parse_color(text: &str) -> Result<[f64; 3]> {
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(MpdfuError::usage(
            "--color expects R,G,B components between 0 and 1",
        ));
    }
    let mut color = [0.0_f64; 3];
    for (slot, part) in color.iter_mut().zip(parts.iter()) {
        let value: f64 = part
            .parse()
            .map_err(|_| MpdfuError::usage(format!("invalid colour component '{part}'")))?;
        if !(0.0..=1.0).contains(&value) {
            return Err(MpdfuError::usage(
                "--color components must be between 0 and 1",
            ));
        }
        *slot = value;
    }
    Ok(color)
}

fn parse_alignment(text: &str) -> Result<FieldAlignment> {
    match text.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(FieldAlignment::Left),
        "center" | "centre" => Ok(FieldAlignment::Center),
        "right" => Ok(FieldAlignment::Right),
        other => Err(MpdfuError::usage(format!(
            "--align expects left, center, or right, got '{other}'"
        ))),
    }
}

fn parse_on_off(flag: &str, text: &str) -> Result<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        other => Err(MpdfuError::usage(format!(
            "{flag} expects on or off, got '{other}'"
        ))),
    }
}

fn parse_font_size(text: &str) -> Result<f64> {
    let size: f64 = text
        .parse()
        .map_err(|_| MpdfuError::usage(format!("invalid font size '{text}'")))?;
    if !size.is_finite() || !(0.0..=1000.0).contains(&size) {
        return Err(MpdfuError::usage("font size must be between 0 and 1000"));
    }
    Ok(size)
}

fn parse_options(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|option| !option.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_page(text: &str) -> Result<u32> {
    let page: u32 = text
        .parse()
        .map_err(|_| MpdfuError::usage(format!("invalid page number '{text}'")))?;
    if page == 0 {
        return Err(MpdfuError::usage("page numbers start at 1"));
    }
    Ok(page)
}

fn parse_set(text: &str) -> Result<FieldSet> {
    let (name, value) = text.split_once('=').ok_or_else(|| {
        MpdfuError::usage("--set expects NAME=VALUE (repeat it for list selections)")
    })?;
    if name.trim().is_empty() {
        return Err(MpdfuError::usage("--set needs a non-empty field name"));
    }
    Ok(FieldSet {
        name: name.trim().to_owned(),
        values: vec![value.to_owned()],
    })
}

/// Group repeated `--set` pairs by name, preserving value order.
fn group_sets(sets: Vec<FieldSet>) -> Vec<FieldSet> {
    let mut grouped: Vec<FieldSet> = Vec::new();
    for set in sets {
        if let Some(existing) = grouped
            .iter_mut()
            .find(|candidate| candidate.name == set.name)
        {
            existing.values.extend(set.values);
        } else {
            grouped.push(set);
        }
    }
    grouped
}

fn run(task: &FormTask, invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let mut observer = NoopObserver;
    execute_task(task, &invocation.context, &mut observer)
}

fn subcommand_inspect(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    while let Some(token) = tokens.next_token() {
        if is_flag(&token) {
            return Err(unknown_option("inspect", &token));
        }
        inputs.push(token.text.clone());
    }
    let input = one_input(&inputs, "inspect")?;
    run(&FormTask::new(input, FormOperation::Inspect), invocation)
}

fn subcommand_fill(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut sets: Vec<FieldSet> = Vec::new();
    let mut flatten = false;
    let mut annotations = false;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--set" => {
                let value = tokens.value(&token, "--set")?;
                sets.push(parse_set(&value)?);
            }
            "--flatten" => flatten = true,
            "--annotations" => annotations = true,
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("fill", &token)),
        }
    }
    if annotations && !flatten {
        return Err(MpdfuError::usage(
            "form fill: --annotations only applies together with --flatten",
        ));
    }
    if sets.is_empty() {
        return Err(MpdfuError::usage(
            "form fill needs at least one --set NAME=VALUE",
        ));
    }
    let input = one_input(&inputs, "fill")?;
    run(
        &FormTask::new(
            input,
            FormOperation::Fill {
                fields: group_sets(sets),
                flatten,
                annotations,
                output,
            },
        ),
        invocation,
    )
}

fn subcommand_export(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut format: Option<DataFormat> = None;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--format" => {
                let value = tokens.value(&token, "--format")?;
                format = Some(DataFormat::parse(&value).ok_or_else(|| {
                    MpdfuError::usage(format!(
                        "form export: --format expects fdf, xfdf, json, or csv, got '{value}'"
                    ))
                })?);
            }
            "--data-out" | "--out" => {
                output = Some(PathBuf::from(tokens.value(&token, "--data-out")?));
            }
            _ => return Err(unknown_option("export", &token)),
        }
    }
    let input = one_input(&inputs, "export")?;
    let format =
        format.ok_or_else(|| MpdfuError::usage("form export needs --format fdf|xfdf|json|csv"))?;
    run(
        &FormTask::new(input, FormOperation::Export { format, output }),
        invocation,
    )
}

fn subcommand_import(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut data: Option<PathBuf> = None;
    let mut format: Option<DataFormat> = None;
    let mut mismatch = MismatchPolicy::default();
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--data" => data = Some(PathBuf::from(tokens.value(&token, "--data")?)),
            "--format" => {
                let value = tokens.value(&token, "--format")?;
                format = Some(DataFormat::parse(&value).ok_or_else(|| {
                    MpdfuError::usage(format!(
                        "form import: --format expects fdf, xfdf, json, or csv, got '{value}'"
                    ))
                })?);
            }
            "--on-mismatch" => {
                let value = tokens.value(&token, "--on-mismatch")?;
                mismatch = MismatchPolicy::parse(&value).ok_or_else(|| {
                    MpdfuError::usage(format!(
                        "form import: --on-mismatch expects skip or fail, got '{value}'"
                    ))
                })?;
            }
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("import", &token)),
        }
    }
    let input = one_input(&inputs, "import")?;
    let data = data.ok_or_else(|| MpdfuError::usage("form import needs --data <FILE>"))?;
    run(
        &FormTask::new(
            input,
            FormOperation::Import {
                data,
                format,
                mismatch,
                output,
            },
        ),
        invocation,
    )
}

fn subcommand_reset(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--field" => fields.push(tokens.value(&token, "--field")?),
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("reset", &token)),
        }
    }
    let input = one_input(&inputs, "reset")?;
    run(
        &FormTask::new(input, FormOperation::Reset { fields, output }),
        invocation,
    )
}

fn subcommand_flatten(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut annotations = false;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--annotations" => annotations = true,
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("flatten", &token)),
        }
    }
    let input = one_input(&inputs, "flatten")?;
    run(
        &FormTask::new(
            input,
            FormOperation::Flatten {
                annotations,
                output,
            },
        ),
        invocation,
    )
}

fn subcommand_create(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut name: Option<String> = None;
    let mut kind: Option<mpdfu_engine::AcroFieldKind> = None;
    let mut page = 1_u32;
    let mut rect: Option<mpdfu_engine::PageBox> = None;
    let mut value: Option<String> = None;
    let mut default_value: Option<String> = None;
    let mut tooltip: Option<String> = None;
    let mut required = false;
    let mut read_only = false;
    let mut multiline = false;
    let mut multi_select = false;
    let mut options: Vec<String> = Vec::new();
    let mut font_size: Option<f64> = None;
    let mut color: Option<[f64; 3]> = None;
    let mut alignment = FieldAlignment::default();
    let mut caption: Option<String> = None;
    let mut action: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--name" => name = Some(tokens.value(&token, "--name")?),
            "--type" => {
                let text = tokens.value(&token, "--type")?;
                kind = Some(field_kind_from_name(&text).ok_or_else(|| {
                    MpdfuError::usage(format!(
                        "form create: --type expects text, checkbox, radio, combo, list, pushbutton, or signature, got '{text}'"
                    ))
                })?);
            }
            "--page" => page = parse_page(&tokens.value(&token, "--page")?)?,
            "--rect" => rect = Some(parse_rect(&tokens.value(&token, "--rect")?)?),
            "--value" => value = Some(tokens.value(&token, "--value")?),
            "--default" => default_value = Some(tokens.value(&token, "--default")?),
            "--tooltip" => tooltip = Some(tokens.value(&token, "--tooltip")?),
            "--required" => required = true,
            "--read-only" => read_only = true,
            "--multiline" => multiline = true,
            "--multi-select" => multi_select = true,
            "--options" => options.extend(parse_options(&tokens.value(&token, "--options")?)),
            "--font-size" => {
                font_size = Some(parse_font_size(&tokens.value(&token, "--font-size")?)?);
            }
            "--color" => color = Some(parse_color(&tokens.value(&token, "--color")?)?),
            "--align" => alignment = parse_alignment(&tokens.value(&token, "--align")?)?,
            "--caption" => caption = Some(tokens.value(&token, "--caption")?),
            "--action" => action = Some(tokens.value(&token, "--action")?),
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("create", &token)),
        }
    }
    let input = one_input(&inputs, "create")?;
    let name = name.ok_or_else(|| MpdfuError::usage("form create needs --name <NAME>"))?;
    let kind = kind.ok_or_else(|| MpdfuError::usage("form create needs --type <TYPE>"))?;
    let rect = rect.ok_or_else(|| MpdfuError::usage("form create needs --rect X,Y,W,H"))?;
    let push_action = match action.as_deref() {
        None => None,
        Some(text) => {
            if let Some(uri) = text.strip_prefix("uri:") {
                Some(mpdfu_engine::PushButtonAction::Uri(uri.to_owned()))
            } else if let Some(page) = text.strip_prefix("page:") {
                Some(mpdfu_engine::PushButtonAction::GoToPage(parse_page(page)?))
            } else {
                return Err(MpdfuError::usage(
                    "form create: --action expects uri:<text> or page:<n>",
                ));
            }
        }
    };
    let mut spec = NewAcroField::new(name, kind).on_page(page).at(rect);
    spec.value = value;
    spec.default_value = default_value;
    spec.tooltip = tooltip;
    spec.required = required;
    spec.read_only = read_only;
    spec.options = options;
    spec.multiline = multiline;
    spec.multi_select = multi_select;
    spec.font_size = font_size;
    spec.color = color;
    spec.alignment = alignment;
    spec.button_caption = caption;
    spec.push_action = push_action;
    run(
        &FormTask::new(input, FormOperation::Create { spec, output }),
        invocation,
    )
}

fn subcommand_edit(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut field: Option<String> = None;
    let mut edit = AcroFieldEdit::new();
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--field" => field = Some(tokens.value(&token, "--field")?),
            "--name" => edit.new_name = Some(tokens.value(&token, "--name")?),
            "--tooltip" => edit.tooltip = Some(tokens.value(&token, "--tooltip")?),
            "--default" => edit.default_value = Some(tokens.value(&token, "--default")?),
            "--required" => {
                edit.required = Some(parse_on_off(
                    "--required",
                    &tokens.value(&token, "--required")?,
                )?);
            }
            "--read-only" => {
                edit.read_only = Some(parse_on_off(
                    "--read-only",
                    &tokens.value(&token, "--read-only")?,
                )?);
            }
            "--rect" => edit.rect = Some(parse_rect(&tokens.value(&token, "--rect")?)?),
            "--page" => edit.page_number = Some(parse_page(&tokens.value(&token, "--page")?)?),
            "--font-size" => {
                edit.font_size = Some(parse_font_size(&tokens.value(&token, "--font-size")?)?);
            }
            "--color" => edit.color = Some(parse_color(&tokens.value(&token, "--color")?)?),
            "--align" => edit.alignment = Some(parse_alignment(&tokens.value(&token, "--align")?)?),
            "--multiline" => {
                edit.multiline = Some(parse_on_off(
                    "--multiline",
                    &tokens.value(&token, "--multiline")?,
                )?);
            }
            "--options" => {
                edit.options = Some(parse_options(&tokens.value(&token, "--options")?));
            }
            "--action" => {
                let text = tokens.value(&token, "--action")?;
                if let Some(uri) = text.strip_prefix("uri:") {
                    edit.push_action = Some(mpdfu_engine::PushButtonAction::Uri(uri.to_owned()));
                } else if let Some(page) = text.strip_prefix("page:") {
                    edit.push_action =
                        Some(mpdfu_engine::PushButtonAction::GoToPage(parse_page(page)?));
                } else {
                    return Err(MpdfuError::usage(
                        "form edit: --action expects uri:<text> or page:<n>",
                    ));
                }
            }
            "--caption" => edit.caption = Some(tokens.value(&token, "--caption")?),
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("edit", &token)),
        }
    }
    let input = one_input(&inputs, "edit")?;
    let name = field.ok_or_else(|| MpdfuError::usage("form edit needs --field <NAME>"))?;
    if edit.is_empty() {
        return Err(MpdfuError::usage(
            "form edit needs at least one property flag (--name, --tooltip, --default, --required, --read-only, --rect, --page, --font-size, --color, --align, --multiline, --options, --action, or --caption)",
        ));
    }
    run(
        &FormTask::new(input, FormOperation::Edit { name, edit, output }),
        invocation,
    )
}

fn subcommand_delete(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--field" => names.push(tokens.value(&token, "--field")?),
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("delete", &token)),
        }
    }
    let input = one_input(&inputs, "delete")?;
    if names.is_empty() {
        return Err(MpdfuError::usage(
            "form delete needs at least one --field <NAME>",
        ));
    }
    run(
        &FormTask::new(input, FormOperation::Delete { names, output }),
        invocation,
    )
}

fn subcommand_tab_order(
    tokens: &mut Tokens<'_>,
    invocation: &CommandInvocation,
) -> Result<CommandOutcome> {
    let mut inputs: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let mut page: Option<u32> = None;
    let mut output: Option<PathBuf> = None;
    while let Some(token) = tokens.next_token() {
        if !is_flag(&token) {
            inputs.push(token.text.clone());
            continue;
        }
        match flag_name(&token) {
            "--order" => order = parse_options(&tokens.value(&token, "--order")?),
            "--page" => page = Some(parse_page(&tokens.value(&token, "--page")?)?),
            "--out" => output = Some(PathBuf::from(tokens.value(&token, "--out")?)),
            _ => return Err(unknown_option("tab-order", &token)),
        }
    }
    let input = one_input(&inputs, "tab-order")?;
    if order.is_empty() {
        return Err(MpdfuError::usage(
            "form tab-order needs --order NAME,NAME,... (use 'mpdfu form inspect' to see the current order)",
        ));
    }
    run(
        &FormTask::new(
            input,
            FormOperation::TabOrder {
                order,
                page,
                output,
            },
        ),
        invocation,
    )
}

fn subcommand_help(tokens: &mut Tokens<'_>) -> Result<CommandOutcome> {
    let topic = tokens.next_token().map(|token| token.text);
    let text = match topic.as_deref() {
        None => FORM_HELP.to_owned(),
        Some("inspect") => sub_help(
            "inspect",
            "<INPUT>",
            "Inspect fields, properties, tab order, and XFA status.",
        ),
        Some("fill") => sub_help(
            "fill",
            "<INPUT> --set <NAME=VALUE>... [--flatten [--annotations]] [--out <PATH>]",
            "Fill fields; repeated --set flags for one field become a multi-value list selection.",
        ),
        Some("export") => sub_help(
            "export",
            "<INPUT> --format fdf|xfdf|json|csv [--data-out <PATH>]",
            "Export field data to a data file (default <stem>-form.<ext>).",
        ),
        Some("import") => sub_help(
            "import",
            "<INPUT> --data <FILE> [--format fdf|xfdf|json|csv] [--on-mismatch skip|fail] [--out <PATH>]",
            "Import field data; mismatched names are reported with counts.",
        ),
        Some("reset") => sub_help(
            "reset",
            "<INPUT> [--field <NAME>]... [--out <PATH>]",
            "Restore defaults for all fields or the named subset.",
        ),
        Some("flatten") => sub_help(
            "flatten",
            "<INPUT> [--annotations] [--out <PATH>]",
            "Flatten fields (and optionally annotations) into static content. This is destructive: the interactive form is removed.",
        ),
        Some("create") => sub_help(
            "create",
            "<INPUT> --name <NAME> --type text|checkbox|radio|combo|list|pushbutton|signature --page <N> --rect X,Y,W,H [--value <V>] [--default <V>] [--options A,B] [--tooltip <T>] [--required] [--read-only] [--multiline] [--multi-select] [--font-size <N>] [--color R,G,B] [--align left|center|right] [--caption <TEXT>] [--action uri:<TEXT>|page:<N>] [--out <PATH>]",
            "Create a field on a page.",
        ),
        Some("edit") => sub_help(
            "edit",
            "<INPUT> --field <NAME> [--name <NEW>] [--tooltip <T>] [--default <V>] [--required on|off] [--read-only on|off] [--rect X,Y,W,H] [--page <N>] [--font-size <N>] [--color R,G,B] [--align left|center|right] [--multiline on|off] [--options A,B] [--action uri:<TEXT>|page:<N>] [--caption <TEXT>] [--out <PATH>]",
            "Edit field properties, position, or name.",
        ),
        Some("delete") => sub_help(
            "delete",
            "<INPUT> --field <NAME>... [--out <PATH>]",
            "Delete fields without damaging siblings.",
        ),
        Some("tab-order") => sub_help(
            "tab-order",
            "<INPUT> --order NAME,NAME,... [--page <N>] [--out <PATH>]",
            "Rewrite the document tab order, or one page's widget order with --page.",
        ),
        Some(other) => {
            return Err(MpdfuError::usage(format!(
                "unknown form help topic '{other}'; run 'mpdfu form help'"
            )));
        }
    };
    Ok(CommandOutcome::new("form help").detail(text))
}

fn sub_help(subcommand: &str, usage: &str, about: &str) -> String {
    format!(
        "mpdfu form {subcommand} - {about}\n\nUsage: mpdfu form {subcommand} {usage} [GLOBAL FLAGS]\n\nGlobal flags (before or after the command): --json, --out-dir, --overwrite, --dry-run, --yes, --quiet, --verbose, --deterministic, --password, --password-stdin.\n"
    )
}

/// Overview printed by `mpdfu form help`.
pub const FORM_HELP: &str = "\
mpdfu form - inspect and edit interactive form fields

Usage: mpdfu form <SUBCOMMAND> [ARGS]... [GLOBAL FLAGS]

Subcommands:
  inspect   <INPUT>
  fill      <INPUT> --set <NAME=VALUE>... [--flatten [--annotations]] [--out <PATH>]
  export    <INPUT> --format fdf|xfdf|json|csv [--data-out <PATH>]
  import    <INPUT> --data <FILE> [--format fdf|xfdf|json|csv] [--on-mismatch skip|fail] [--out <PATH>]
  reset     <INPUT> [--field <NAME>]... [--out <PATH>]
  flatten   <INPUT> [--annotations] [--out <PATH>]
  create    <INPUT> --name <NAME> --type <TYPE> --page <N> --rect X,Y,W,H [...] [--out <PATH>]
  edit      <INPUT> --field <NAME> [PROPERTY FLAGS] [--out <PATH>]
  delete    <INPUT> --field <NAME>... [--out <PATH>]
  tab-order <INPUT> --order NAME,NAME,... [--page <N>] [--out <PATH>]
  help      [SUBCOMMAND]

Field types: text, checkbox, radio, combo, list, pushbutton, signature.
Default outputs: <stem>-form.pdf (edits), <stem>-flatten.pdf (flatten),
<stem>-form.<ext> (data exports). Inputs are never modified.

Run 'mpdfu form help <SUBCOMMAND>' for one subcommand.
";

#[cfg(test)]
mod tests {
    use super::{FORM_HELP, dispatch};
    use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext};

    fn invocation(args: &[&str]) -> CommandInvocation {
        CommandInvocation::new(
            "form",
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            OperationContext::new(),
        )
    }

    fn dispatch_err(args: &[&str]) -> MpdfuError {
        match dispatch(&invocation(args)) {
            Ok(_) => MpdfuError::internal("dispatch unexpectedly succeeded"),
            Err(err) => err,
        }
    }

    #[test]
    fn help_lists_every_subcommand_and_topic() -> mpdfu_runtime::Result<()> {
        assert!(FORM_HELP.contains("inspect"));
        assert!(FORM_HELP.contains("flatten"));
        assert!(FORM_HELP.contains("tab-order"));
        let outcome = dispatch(&invocation(&["help"]));
        assert!(outcome.is_ok());
        let outcome = dispatch(&invocation(&["help", "fill"]))?;
        assert!(outcome.detail.contains("mpdfu form fill"));
        let err = dispatch_err(&["help", "nope"]);
        assert_eq!(err.exit_code(), 2);
        Ok(())
    }

    #[test]
    fn missing_and_unknown_subcommands_are_usage_errors() {
        for args in [
            vec![],
            vec!["bogus"],
            vec!["inspect"],
            vec!["inspect", "a.pdf", "b.pdf"],
        ] {
            let err = dispatch_err(&args);
            assert_eq!(err.exit_code(), 2, "args {args:?}: {err}");
        }
    }

    #[test]
    fn subcommand_flags_are_validated_before_touching_files() {
        for args in [
            vec!["fill", "a.pdf"],
            vec!["fill", "a.pdf", "--set", "no-equals"],
            vec!["fill", "a.pdf", "--annotations"],
            vec!["fill", "a.pdf", "--bogus"],
            vec!["export", "a.pdf"],
            vec!["export", "a.pdf", "--format", "xml"],
            vec!["import", "a.pdf"],
            vec![
                "import",
                "a.pdf",
                "--data",
                "d.json",
                "--on-mismatch",
                "explode",
            ],
            vec!["flatten"],
            vec![
                "create",
                "a.pdf",
                "--name",
                "x",
                "--type",
                "nope",
                "--page",
                "1",
                "--rect",
                "0,0,10,10",
            ],
            vec![
                "create",
                "a.pdf",
                "--name",
                "x",
                "--type",
                "text",
                "--page",
                "0",
                "--rect",
                "0,0,10,10",
            ],
            vec![
                "create", "a.pdf", "--name", "x", "--type", "text", "--page", "1", "--rect",
                "0,0,0,10",
            ],
            vec!["edit", "a.pdf", "--field", "x"],
            vec!["edit", "a.pdf", "--field", "x", "--required", "maybe"],
            vec!["delete", "a.pdf"],
            vec!["tab-order", "a.pdf"],
            vec!["reset", "a.pdf", "--out"],
        ] {
            let err = dispatch_err(&args);
            assert_eq!(err.exit_code(), 2, "args {args:?}: {err}");
        }
    }

    #[test]
    fn missing_input_file_maps_to_exit_three() {
        let err = dispatch_err(&["inspect", "definitely-missing-form-fixture.pdf"]);
        assert_eq!(err.exit_code(), 3);
    }

    #[test]
    fn terminator_treats_dash_tokens_as_paths() {
        let err = dispatch_err(&["inspect", "--", "--weird.pdf"]);
        assert_eq!(err.exit_code(), 3);
    }
}
