//! Help text and the stable grammar snapshot, generated from the same
//! registration tables and flag descriptors the parser uses.

use std::fmt::Write as _;

use serde_json::{Value, json};

use mpdfu_runtime::DomainRegistration;

use crate::envelope::{EXIT_CODES, SCHEMA_VERSION};
use crate::parser::GLOBAL_FLAGS;
use crate::{DOMAINS, IMPLEMENTED_VERBS, VERB_ORDER, all_handlers};

/// Find the `(domain, verb, about)` registration for `verb`.
#[must_use]
pub fn lookup_command(verb: &str) -> Option<(&'static str, &'static str)> {
    for domain in DOMAINS {
        for command in domain.commands {
            if command.verb == verb {
                return Some((domain.domain, command.about));
            }
        }
    }
    None
}

/// Whether `verb` is already implemented in this build.
#[must_use]
pub fn is_implemented(verb: &str) -> bool {
    IMPLEMENTED_VERBS.contains(&verb)
}

fn global_flag_lines() -> String {
    let mut out = String::new();
    for flag in GLOBAL_FLAGS {
        let display = match flag.short {
            Some(short) => format!("{short}, {}", flag.name),
            None => flag.name.to_owned(),
        };
        let display = if flag.takes_value {
            format!("{display} {}", flag.value_name)
        } else {
            display
        };
        let _ = writeln!(out, "  {display:<24} {}", flag.description);
    }
    out
}

fn exit_code_lines() -> String {
    let mut out = String::new();
    for (code, meaning) in EXIT_CODES {
        let _ = writeln!(out, "  {code} {meaning}");
    }
    out
}

/// Root `--help` text: every verb in canonical order with its domain
/// description, the global flags, and the exit-code table.
#[must_use]
pub fn root_help_text() -> String {
    let mut out = String::from(
        "mpdfu - offline PDF utility command line\n\
         \n\
         Usage: mpdfu <COMMAND> [GLOBAL FLAGS]\n\
         \n\
         Commands:\n",
    );
    let mut listed: Vec<&str> = Vec::new();
    for verb in VERB_ORDER {
        if let Some((_, about)) = lookup_command(verb) {
            let _ = writeln!(out, "  {verb:<15} {about}");
            listed.push(verb);
        }
    }
    // Any future registration outside the canonical order still shows.
    for domain in DOMAINS {
        for command in domain.commands {
            if !listed.contains(&command.verb) {
                let _ = writeln!(out, "  {:<15} {}", command.verb, command.about);
                listed.push(command.verb);
            }
        }
    }
    out.push_str("\nGlobal flags (accepted before or after the command):\n");
    out.push_str(&global_flag_lines());
    out.push_str("\nExit codes:\n");
    out.push_str(&exit_code_lines());
    out.push_str(
        "\nPasswords: --password, then the MPDFU_PASSWORD environment variable, \
         then --password-stdin, then an interactive prompt when stdin is a terminal.\n\
         JSON: --json prints exactly one structured result object on stdout.\n\
         Unimplemented commands exit with status 2.\n\
         Run 'mpdfu <COMMAND> --help' for per-command help.\n",
    );
    out
}

/// Help text for one verb, or `None` when the verb is not registered.
#[must_use]
#[allow(
    clippy::too_many_lines,
    reason = "per-verb argument and example tables live in one visible place"
)]
pub fn verb_help_text(verb: &str) -> Option<String> {
    let (domain, about) = lookup_command(verb)?;
    let usage_args = all_handlers()
        .iter()
        .find(|handler| handler.verb == verb)
        .map_or("[ARGS]...", |handler| handler.usage);
    let mut out = String::new();
    let _ = writeln!(out, "mpdfu {verb} - {about}");
    let _ = writeln!(out, "Domain: {domain}");
    let _ = writeln!(out, "\nUsage: mpdfu {verb} {usage_args} [GLOBAL FLAGS]");
    out.push_str("\nArguments:\n");
    if verb == "inspect" {
        out.push_str("  <INPUT>  Input PDF file to inspect\n");
    } else if verb == "batch" {
        out.push_str(concat!(
            "  --operation <VERB>    Implemented operation to apply to every item\n",
            "  --input <PATH>        Start a new item with this input (repeatable)\n",
            "  --input-add <PATH>    Add a further input to the current item\n",
            "  --input-list <FILE>   Read one input path per line (# comments)\n",
            "  --arg <TOKEN>         Append one argv token to the item template (repeatable)\n",
            "  --stop-on-error       Stop after the first failed item (default: continue)\n",
            "  --report <PATH>       Write a local JSON/text report atomically\n",
            "  --report-format       json (default) or text\n",
            "  --cli-bin <PATH>      Explicit local mpdfu executable path\n",
            "  --cancel-file <PATH>  Request cancellation while this file exists\n",
        ));
    } else if verb == "ocr" {
        out.push_str(concat!(
            "  <INPUT>                  Image or image-only PDF to recognize\n",
            "  --pages <RANGE>          1-based range: 1-3,5,last, 4- (default: all)\n",
            "  --lang <CODE>            Language codes (comma-separated/repeatable; replaces the default eng)\n",
            "  --dpi <N>                Rasterisation DPI, 72..600 (default: 300)\n",
            "  --orientation auto|on|off  Deskew/orientation mode (default: auto)\n",
            "  --deskew auto|on|off     Alias for --orientation\n",
            "  --helper <PATH>          Explicit local OCR helper executable\n",
            "  --helper-sha256 <HEX>    Required helper SHA-256 (integrity check)\n",
            "  --tessdata <DIR>         Explicit local language-data directory\n",
            "  --config-dir <DIR>       Override the per-user config directory\n",
            "  --out <PATH>             Explicit output path (default: <stem>-ocr.pdf)\n",
        ));
    } else if verb == "image2pdf" {
        out.push_str(concat!(
            "  <INPUT>...                    PNG, JPEG, TIFF (multi-page), BMP or WebP images\n",
            "  --page-size a4|letter|SIZE    Sheet size or explicit 210x297mm (default: A4)\n",
            "  --orientation portrait|landscape  Page orientation (default: portrait)\n",
            "  --margin <POINTS>             Uniform margin (default: 36)\n",
            "  --fit fit|actual|crop         fit-to-page, actual-size, crop-to-content (default: fit)\n",
            "  --actual-dpi <N>              DPI for actual-size placement (default: 300)\n",
            "  --order name|input            Sort by filename or keep supplied order (default: name)\n",
            "  --out <PATH>                  Explicit output path (default: <stem>-image2pdf.pdf)\n",
            "  --base-stem <NAME>            Base name when several images are supplied\n",
            "  --ocr                         Add a local OCR searchable text layer\n",
            "  --ocr-lang <CODE>             OCR language codes (default: eng)\n",
            "  --ocr-helper <PATH>           Explicit local OCR helper executable\n",
            "  --ocr-tessdata <DIR>          Explicit local language-data directory\n",
            "  --ocr-dpi <N>                 OCR DPI, 72..600 (default: 300)\n",
        ));
    } else if verb == "scan" {
        out.push_str(concat!(
            "  --backend sane|wia|imagecapture  Local scanner adapter (default: platform)\n",
            "  --device <ID>                 Device id (default: first available)\n",
            "  --dpi <N>                     Resolution (default: 300)\n",
            "  --color color|grayscale|monochrome  Colour mode (default: color)\n",
            "  --duplex single|long-edge|short-edge  Duplex mode (default: single)\n",
            "  --page-size SIZE              Page size (default: a4)\n",
            "  --multi-page / --single-page  Collect multiple pages into one PDF (default: multi)\n",
            "  --timeout <SECONDS>           Hard helper timeout (default: 30)\n",
            "  --max-pages <N>               Maximum pages collected (default: 20)\n",
            "  --base-stem <NAME>            Output base name (default: scan)\n",
            "  --list-devices                List devices for the chosen backend\n",
            "  --list-backends               List backends and availability\n",
            "  --save-settings               Persist these capture settings\n",
            "  --ocr [--ocr-lang CODE ...]   Add a local OCR searchable text layer\n",
        ));
    } else if verb == "convert" {
        out.push_str(concat!(
            "  <FORMAT>                  docx|xlsx|pptx|html|rtf|txt|png|jpg|tiff|pdfa\n",
            "  <INPUT>                   Source PDF file\n",
            "  --out <PATH>              Output file or base name (default: <stem>-<format>.<ext>)\n",
            "  --pages <RANGES>          1-based pages: 1-3,5,last, 4- (default: all)\n",
            "  --pdfa-profile <PROFILE>  2b (default), 1b or 3b (PDF/A target only)\n",
            "  --dpi <N>                 Rasterisation DPI, 72..600 (default: 200)\n",
            "  --jpeg-quality <N>        JPEG quality, 1..100 (default: 85)\n",
            "  --ocr                     Route scanned/image-only pages through local OCR\n",
            "  --ocr-lang <CODE>         OCR language codes (default: eng; implies --ocr)\n",
            "  --ocr-helper <PATH>       Explicit local OCR helper executable\n",
            "  --ocr-tessdata <DIR>      Explicit local language-data directory\n",
            "  --ocr-dpi <N>             OCR preprocessing DPI, 72..600 (default: 300)\n",
        ));
    } else if verb == "langpack" {
        out.push_str(concat!(
            "  install --dir <DIR>      Install packs from a local directory\n",
            "          [--lang <CODE>]  Limit installation to these codes\n",
            "  list                     List installed local packs with checksums\n",
            "  remove <CODE>...         Remove installed local packs\n",
            "  help                     Show this summary\n",
            "  --config-dir <DIR>       Override the per-user config directory\n",
        ));
    } else {
        let _ = writeln!(
            out,
            "  [ARGS]...  Verb-specific arguments defined by the {domain} domain"
        );
    }
    out.push_str("\nGlobal flags (accepted before or after the command):\n");
    out.push_str(&global_flag_lines());
    if is_implemented(verb) {
        out.push_str("\nStatus: implemented in this build.\n");
    } else {
        out.push_str(
            "\nStatus: not implemented yet in this build; \
             running it exits with status 2.\n",
        );
    }
    out.push_str("\nExit codes:\n");
    out.push_str(&exit_code_lines());
    if verb == "inspect" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu inspect report.pdf\n  \
             mpdfu --json inspect report.pdf\n",
        );
    } else if verb == "batch" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu batch --operation rotate --input a.pdf --arg --angle --arg 90 --arg '{input}'\n  \
             mpdfu batch --operation encrypt --input-list files.txt \\\n      \
             --arg --user-password --arg open --arg '{input}' --report batch-report.json --json\n",
        );
    } else if verb == "ocr" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu ocr scan.pdf\n  \
             mpdfu ocr scan.pdf --pages 1-3 --lang eng --orientation auto --json\n  \
             mpdfu ocr photo.png --helper /local/bin/tesseract --tessdata /local/tessdata\n",
        );
    } else if verb == "image2pdf" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu image2pdf front.png back.jpg --page-size a4 --fit fit\n  \
             mpdfu image2pdf scan.tiff --orientation landscape --order input --json\n  \
             mpdfu image2pdf page.png --ocr --ocr-lang eng --ocr-helper /local/bin/helper\n",
        );
    } else if verb == "scan" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu scan --backend sane --list-devices\n  \
             mpdfu scan --device scanner-1 --dpi 300 --duplex long-edge --json\n  \
             mpdfu scan --backend wia --save-settings --ocr --ocr-lang eng\n",
        );
    } else if verb == "convert" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu convert docx report.pdf --pages 1-3 --out report.docx\n  \
             mpdfu convert png report.pdf --dpi 200 --out-dir ./pages --json\n  \
             mpdfu convert pdfa report.pdf --pdfa-profile 2b --out archive.pdf\n  \
             mpdfu convert txt scan.pdf --ocr --ocr-lang eng --ocr-helper /local/bin/helper\n",
        );
    } else if verb == "langpack" {
        out.push_str(
            "\nExamples:\n  \
             mpdfu langpack list\n  \
             mpdfu langpack install --dir ./language-packs --lang fra\n  \
             mpdfu langpack remove fra\n",
        );
    }
    Some(out)
}

fn grammar_verb(
    handlers: &[mpdfu_runtime::VerbHandler],
    verb: &'static str,
    domain: &DomainRegistration,
    about: &str,
) -> Value {
    let usage_args = handlers
        .iter()
        .find(|handler| handler.verb == verb)
        .map_or("[ARGS]...", |handler| handler.usage);
    json!({
        "verb": verb,
        "domain": domain.domain,
        "about": about,
        "usage_args": usage_args,
        "implemented": is_implemented(verb),
    })
}

/// The stable CLI grammar snapshot as a JSON value.
///
/// Built from the parser descriptors, the domain registrations, the
/// canonical verb order, and the implemented-verb list. The committed
/// `cli-grammar.json` must equal this value; tests fail on any
/// unapproved verb or flag change.
#[must_use]
pub fn grammar_json() -> Value {
    let handlers = all_handlers();
    let mut verbs: Vec<Value> = Vec::new();
    let mut listed: Vec<&'static str> = Vec::new();
    for verb in VERB_ORDER {
        for domain in DOMAINS {
            for command in domain.commands {
                if command.verb == *verb {
                    verbs.push(grammar_verb(&handlers, verb, domain, command.about));
                    listed.push(verb);
                }
            }
        }
    }
    for domain in DOMAINS {
        for command in domain.commands {
            if !listed.contains(&command.verb) {
                verbs.push(grammar_verb(&handlers, command.verb, domain, command.about));
                listed.push(command.verb);
            }
        }
    }
    let global_flags: Vec<Value> = GLOBAL_FLAGS
        .iter()
        .map(|flag| {
            json!({
                "name": flag.name,
                "short": flag.short,
                "takes_value": flag.takes_value,
                "value_name": if flag.takes_value { flag.value_name } else { "" },
                "description": flag.description,
            })
        })
        .collect();
    let exit_codes: Vec<Value> = EXIT_CODES
        .iter()
        .map(|(code, meaning)| json!({ "code": code, "meaning": meaning }))
        .collect();
    json!({
        "binary": "mpdfu",
        "version": env!("CARGO_PKG_VERSION"),
        "schema_version": SCHEMA_VERSION,
        "unimplemented_exit_code": 2,
        "envelope_schema": "schemas/envelope.json",
        "inspect_result_schema": "schemas/inspect-result.json",
        "batch_result_schema": "schemas/batch-result.json",
        "password_precedence": [
            "--password flag",
            "MPDFU_PASSWORD environment variable",
            "--password-stdin",
            "interactive TTY prompt",
        ],
        "global_flags": global_flags,
        "verbs": verbs,
        "exit_codes": exit_codes,
    })
}

#[cfg(test)]
mod tests {
    use super::{grammar_json, lookup_command, root_help_text, verb_help_text};
    use crate::{VERB_ORDER, parser::GLOBAL_FLAGS};

    #[test]
    fn root_help_lists_all_verbs_flags_and_codes() {
        let help = root_help_text();
        assert_eq!(VERB_ORDER.len(), 26);
        for verb in VERB_ORDER {
            assert!(help.contains(verb), "root help missing verb {verb}");
            let (_, about) = lookup_command(verb).unwrap_or(("?", "?"));
            assert!(help.contains(about), "root help missing about for {verb}");
        }
        for flag in GLOBAL_FLAGS {
            assert!(help.contains(flag.name), "root help missing {}", flag.name);
        }
        for code in 0..=9_u8 {
            assert!(help.contains(&format!("  {code} ")), "missing exit {code}");
        }
    }

    #[test]
    fn every_verb_has_help() {
        for verb in VERB_ORDER {
            let text = verb_help_text(verb).unwrap_or_default();
            assert!(!text.is_empty(), "missing help for {verb}");
            assert!(text.contains(&format!("mpdfu {verb}")), "help title {verb}");
            assert!(text.contains("Usage:"), "help usage {verb}");
            assert!(text.contains("--json"), "help globals {verb}");
        }
        assert!(
            verb_help_text("inspect")
                .unwrap_or_default()
                .contains("implemented in this build")
        );
        assert!(
            verb_help_text("merge")
                .unwrap_or_default()
                .contains("implemented in this build")
        );
        assert!(
            verb_help_text("image2pdf")
                .unwrap_or_default()
                .contains("implemented in this build")
        );
        assert!(
            verb_help_text("scan")
                .unwrap_or_default()
                .contains("implemented in this build")
        );
        assert!(verb_help_text("no-such-verb").is_none());
    }

    #[test]
    fn grammar_covers_the_contract() {
        let grammar = grammar_json();
        let verbs = grammar["verbs"].as_array().cloned().unwrap_or_default();
        assert_eq!(verbs.len(), 26);
        let names: Vec<&str> = verbs.iter().filter_map(|v| v["verb"].as_str()).collect();
        assert_eq!(names, VERB_ORDER.to_vec());
        let flags = grammar["global_flags"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(flags.len(), GLOBAL_FLAGS.len());
        let codes = grammar["exit_codes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(codes.len(), 10);
        assert_eq!(grammar["unimplemented_exit_code"], 2);
    }
}
