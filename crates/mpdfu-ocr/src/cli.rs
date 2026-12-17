//! Domain-owned CLI handlers for `ocr` and `langpack`.
//!
//! Arguments are parsed explicitly from the invocation; global flags have
//! already been removed by the CLI frontend. Both handlers delegate to the
//! same [`crate::controller`] and [`crate::langpack`] code the GUI uses.

use std::path::PathBuf;

use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};
use serde_json::json;

use crate::controller::{self, NoopObserver, OcrTask};
use crate::langpack::{LangpackInstall, LangpackStore};
use crate::options::{OcrOptions, OrientationMode, parse_page_range};

/// Parse the `ocr` verb's arguments into a shared task.
///
/// # Errors
/// Usage error for unknown flags, missing values, multiple inputs, or an
/// invalid option.
pub fn parse_ocr_args(args: &[String]) -> Result<OcrTask> {
    let mut options = OcrOptions::default();
    let mut input: Option<PathBuf> = None;
    let mut positional_only = false;
    let mut languages_seen = false;
    let mut index = 0usize;
    while index < args.len() {
        let token = &args[index];
        if positional_only {
            set_input(&mut input, token)?;
            index += 1;
            continue;
        }
        if token == "--" {
            positional_only = true;
            index += 1;
            continue;
        }
        if !token.starts_with('-') {
            set_input(&mut input, token)?;
            index += 1;
            continue;
        }
        let (name, inline) = match token.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (token.as_str(), None),
        };
        match name {
            "--pages" => {
                options.pages = parse_page_range(&value(args, &mut index, inline, name)?)?;
            }
            "--lang" => {
                let value = value(args, &mut index, inline, name)?;
                // An explicit `--lang` replaces the English default, exactly
                // like the GUI language field; only the first occurrence
                // clears the default so repeat/comma forms stay additive.
                if !languages_seen {
                    options.languages.clear();
                    languages_seen = true;
                }
                for code in value.split(',') {
                    let code = code.trim();
                    if !code.is_empty() && !options.languages.iter().any(|item| item == code) {
                        options.languages.push(code.to_owned());
                    }
                }
            }
            "--dpi" => {
                let value = value(args, &mut index, inline, name)?;
                options.dpi = value
                    .parse::<u32>()
                    .map_err(|_| MpdfuError::usage("--dpi needs an integer between 72 and 600"))?;
            }
            "--orientation" | "--deskew" => {
                let value = value(args, &mut index, inline, name)?;
                let mode = OrientationMode::parse(&value).ok_or_else(|| {
                    MpdfuError::usage(format!("{name} must be auto, on, or off (got '{value}')"))
                })?;
                options.orientation = mode;
            }
            "--helper" => {
                options.helper = Some(PathBuf::from(value(args, &mut index, inline, name)?));
            }
            "--helper-sha256" => {
                options.helper_sha256 = Some(value(args, &mut index, inline, name)?);
            }
            "--tessdata" => {
                options.tessdata = Some(PathBuf::from(value(args, &mut index, inline, name)?));
            }
            "--config-dir" => {
                options.config_dir = Some(PathBuf::from(value(args, &mut index, inline, name)?));
            }
            "--out" => {
                options.out = Some(PathBuf::from(value(args, &mut index, inline, name)?));
            }
            other => {
                return Err(MpdfuError::usage(format!("unknown 'ocr' flag '{other}'")));
            }
        }
        index += 1;
    }
    let input = input.ok_or_else(|| MpdfuError::usage("ocr needs one <INPUT> file"))?;
    Ok(OcrTask::new(input, options))
}

fn set_input(slot: &mut Option<PathBuf>, token: &str) -> Result<()> {
    if slot.is_some() {
        return Err(MpdfuError::usage("ocr accepts exactly one input file"));
    }
    *slot = Some(PathBuf::from(token));
    Ok(())
}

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

/// Run the `ocr` verb.
///
/// # Errors
/// Propagates typed errors from the shared controller.
pub fn handle_ocr(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let task = parse_ocr_args(&invocation.args)?;
    controller::execute_task(&task, &invocation.context, &mut NoopObserver)
}

/// Run the `langpack` verb (`install`, `list`, `remove`, `help`).
///
/// # Errors
/// Usage error for an unknown subcommand or bad arguments; typed errors from
/// the local pack store.
#[allow(
    clippy::too_many_lines,
    reason = "each subcommand parses its own explicit flags in one visible place"
)]
pub fn handle_langpack(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = &invocation.args;
    let subcommand = args.first().map(String::as_str).ok_or_else(|| {
        MpdfuError::usage("langpack needs a subcommand: install, list, remove, help")
    })?;
    match subcommand {
        "help" => Ok(CommandOutcome::new(
            "langpack: install --dir <DIR> [--lang CODE]..., list, remove <CODE>...",
        )),
        "list" => {
            let store = store_from_args(&args[1..])?;
            let packs = store.list()?;
            let data = json!({
                "store": store.dir().display().to_string(),
                "packs": packs,
            });
            let detail = if packs.is_empty() {
                "no local language packs installed".to_owned()
            } else {
                packs
                    .iter()
                    .map(|pack| format!("{} ({} bytes, {})", pack.code, pack.bytes, pack.sha256))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(
                CommandOutcome::new(format!("{} language pack(s) installed", packs.len()))
                    .detail(detail)
                    .data(data),
            )
        }
        "install" => {
            let mut source: Option<PathBuf> = None;
            let mut languages: Vec<String> = Vec::new();
            let mut config: Option<PathBuf> = None;
            let mut index = 1usize;
            while index < args.len() {
                let token = &args[index];
                let (name, inline) = match token.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_owned())),
                    None => (token.as_str(), None),
                };
                match name {
                    "--dir" => source = Some(PathBuf::from(value(args, &mut index, inline, name)?)),
                    "--lang" => {
                        let value = value(args, &mut index, inline, name)?;
                        for code in value.split(',') {
                            let code = code.trim();
                            if !code.is_empty() && !languages.iter().any(|item| item == code) {
                                languages.push(code.to_owned());
                            }
                        }
                    }
                    "--config-dir" => {
                        config = Some(PathBuf::from(value(args, &mut index, inline, name)?));
                    }
                    other => {
                        return Err(MpdfuError::usage(format!(
                            "unknown 'langpack install' flag '{other}'"
                        )));
                    }
                }
                index += 1;
            }
            let source = source.ok_or_else(|| {
                MpdfuError::usage("langpack install needs --dir <LOCAL-DIRECTORY>")
            })?;
            let store = LangpackStore::new(config.as_deref());
            if invocation.context.dry_run {
                return Ok(
                    CommandOutcome::new("planned local language-pack install (dry run)")
                        .data(json!({ "source": source, "dry_run": true })),
                );
            }
            let result: LangpackInstall = store.install(&source, &languages)?;
            Ok(CommandOutcome::new(format!(
                "installed {} language pack(s)",
                result.installed.len()
            ))
            .detail(format!("store: {}", store.dir().display()))
            .data(serde_json::to_value(result).unwrap_or_else(|_| json!({}))))
        }
        "remove" => {
            let mut codes: Vec<String> = Vec::new();
            let mut config: Option<PathBuf> = None;
            let mut index = 1usize;
            while index < args.len() {
                let token = &args[index];
                if token == "--config-dir" {
                    config = Some(PathBuf::from(value(args, &mut index, None, token)?));
                } else if token.starts_with('-') {
                    return Err(MpdfuError::usage(format!(
                        "unknown 'langpack remove' flag '{token}'"
                    )));
                } else {
                    codes.push(token.clone());
                }
                index += 1;
            }
            if codes.is_empty() {
                return Err(MpdfuError::usage(
                    "langpack remove needs at least one language code",
                ));
            }
            let store = LangpackStore::new(config.as_deref());
            if invocation.context.dry_run {
                return Ok(
                    CommandOutcome::new("planned language-pack removal (dry run)")
                        .data(json!({ "codes": codes, "dry_run": true })),
                );
            }
            let removed = store.remove(&codes)?;
            Ok(
                CommandOutcome::new(format!("removed {removed} language pack(s)"))
                    .data(json!({ "removed": removed, "codes": codes })),
            )
        }
        other => Err(MpdfuError::usage(format!(
            "unknown langpack subcommand '{other}'; use install, list, remove, or help"
        ))),
    }
}

fn store_from_args(args: &[String]) -> Result<LangpackStore> {
    let mut config: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        if args[index] == "--config-dir" {
            config = Some(PathBuf::from(value(
                args,
                &mut index,
                None,
                "--config-dir",
            )?));
        } else if args[index].starts_with('-') {
            return Err(MpdfuError::usage(format!(
                "unknown 'langpack list' flag '{}'",
                args[index]
            )));
        }
        index += 1;
    }
    Ok(LangpackStore::new(config.as_deref()))
}

/// Dispatch one OCR invocation to its verb handler.
///
/// # Errors
/// Propagates the handler's typed error.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "ocr" => handle_ocr(invocation),
        "langpack" => handle_langpack(invocation),
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the ocr domain"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "ocr",
        usage: "<INPUT> [--pages <RANGE>] [--lang <CODE>] [--dpi <N>] [--orientation auto|on|off] [--helper <PATH>] [--tessdata <DIR>] [--config-dir <DIR>] [--out <PATH>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "langpack",
        usage: "<install|list|remove|help> [--dir <DIR>] [--lang <CODE>] [--config-dir <DIR>]",
        handler: dispatch,
    },
];

#[cfg(test)]
mod tests {
    use super::{HANDLERS, parse_ocr_args};
    use crate::controller::OcrTask;
    use crate::options::{OcrOptions, OrientationMode};
    use mpdfu_runtime::{CommandInvocation, OperationContext};

    #[test]
    fn ocr_argument_parser_covers_flags_and_inline_values() {
        let args: Vec<String> = [
            "scan.pdf",
            "--pages",
            "1-3,5",
            "--lang=eng",
            "--dpi=300",
            "--orientation",
            "off",
            "--helper",
            "/local/tesseract",
            "--tessdata",
            "/local/tessdata",
            "--config-dir",
            "/local/config",
            "--out",
            "result.pdf",
        ]
        .iter()
        .map(|item| (*item).to_owned())
        .collect();
        let parsed = parse_ocr_args(&args);
        assert!(parsed.is_ok());
        let task = parsed.unwrap_or(OcrTask::new("unused", OcrOptions::default()));
        assert_eq!(task.input.to_string_lossy(), "scan.pdf");
        assert_eq!(task.options.pages.resolve(9), vec![1, 2, 3, 5]);
        assert_eq!(task.options.languages, vec!["eng".to_owned()]);
        assert_eq!(task.options.dpi, 300);
        assert_eq!(task.options.orientation, OrientationMode::Off);
        assert!(task.options.helper.is_some());
        assert!(task.options.tessdata.is_some());
        assert!(task.options.config_dir.is_some());
        assert!(task.options.out.is_some());
    }

    /// An explicit `--lang` replaces the English default instead of
    /// appending to it, matching the GUI language field.
    #[test]
    fn explicit_languages_replace_the_english_default() {
        let parse = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|item| (*item).to_owned()).collect();
            parse_ocr_args(&owned)
                .map(|task| task.options.languages)
                .unwrap_or_default()
        };
        assert_eq!(parse(&["scan.pdf"]), vec!["eng".to_owned()]);
        assert_eq!(
            parse(&["scan.pdf", "--lang", "fra"]),
            vec!["fra".to_owned()]
        );
        assert_eq!(
            parse(&["scan.pdf", "--lang", "eng,fra"]),
            vec!["eng".to_owned(), "fra".to_owned()]
        );
        assert_eq!(
            parse(&["scan.pdf", "--lang", "deu", "--lang", "fra"]),
            vec!["deu".to_owned(), "fra".to_owned()]
        );
    }

    #[test]
    fn handler_verbs_match_registration() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(verbs, vec!["ocr", "langpack"]);
        let invocation = CommandInvocation::new("ocr", Vec::new(), OperationContext::new());
        assert!(super::dispatch(&invocation).is_err());
    }
}
