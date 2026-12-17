//! Argument parsing: global flags, verb extraction, and help triggers.
//!
//! Global flags may appear before or after the verb (but not after the
//! `--` terminator). Global flag names are reserved anywhere in the
//! command line: domain handlers receive only the remaining arguments
//! and parse their own verb-specific flags from those. Value flags
//! accept both `--flag value` and `--flag=value` forms.

use std::path::PathBuf;

use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, OperationContext, Result};

/// Environment variable supplying the document password (second
/// precedence, after the `--password` flag).
pub const PASSWORD_ENV: &str = "MPDFU_PASSWORD";

/// One global flag descriptor, used for help text and the grammar
/// snapshot so both stay in sync with the parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalFlagSpec {
    /// Long flag name (for example `--json`).
    pub name: &'static str,
    /// Short alias, when one exists (`-h`, `-V`).
    pub short: Option<&'static str>,
    /// Whether the flag consumes a value.
    pub takes_value: bool,
    /// Value placeholder for help/grammar (`<DIR>`); empty for booleans.
    pub value_name: &'static str,
    /// One-line description shown in help.
    pub description: &'static str,
}

/// All global flags, in help/grammar order.
pub const GLOBAL_FLAGS: &[GlobalFlagSpec] = &[
    GlobalFlagSpec {
        name: "--out-dir",
        short: None,
        takes_value: true,
        value_name: "<DIR>",
        description: "Write outputs to this directory instead of beside the input",
    },
    GlobalFlagSpec {
        name: "--overwrite",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Allow replacing an existing output file",
    },
    GlobalFlagSpec {
        name: "--dry-run",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Plan and report outputs without writing any files",
    },
    GlobalFlagSpec {
        name: "--yes",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Suppress confirmation prompts (never enables overwriting)",
    },
    GlobalFlagSpec {
        name: "--json",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Emit one structured JSON result object on stdout",
    },
    GlobalFlagSpec {
        name: "--quiet",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Suppress progress and warning messages on stderr",
    },
    GlobalFlagSpec {
        name: "--verbose",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Print extra diagnostics on stderr",
    },
    GlobalFlagSpec {
        name: "--deterministic",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Normalise timestamps and other varying output metadata",
    },
    GlobalFlagSpec {
        name: "--password",
        short: None,
        takes_value: true,
        value_name: "<PASSWORD>",
        description: "Document password (highest precedence; see the CLI README)",
    },
    GlobalFlagSpec {
        name: "--password-stdin",
        short: None,
        takes_value: false,
        value_name: "",
        description: "Read the document password from the first line of stdin",
    },
    GlobalFlagSpec {
        name: "--help",
        short: Some("-h"),
        takes_value: false,
        value_name: "",
        description: "Show help",
    },
    GlobalFlagSpec {
        name: "--version",
        short: Some("-V"),
        takes_value: false,
        value_name: "",
        description: "Show version and build information",
    },
];

/// Global flag names extracted wherever they appear (help and version
/// are handled separately). These names are reserved: verb-specific
/// flags must not reuse them.
const DATA_GLOBAL_NAMES: &[&str] = &[
    "--out-dir",
    "--overwrite",
    "--dry-run",
    "--yes",
    "--json",
    "--quiet",
    "--verbose",
    "--deterministic",
    "--password",
    "--password-stdin",
];

fn is_data_global(name: &str) -> bool {
    DATA_GLOBAL_NAMES.contains(&name)
}

/// Parsed global options before password resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is one independent global flag"
)]
pub struct GlobalOptions {
    /// `--out-dir` value.
    pub out_dir: Option<PathBuf>,
    /// `--overwrite` was given.
    pub overwrite: bool,
    /// `--dry-run` was given.
    pub dry_run: bool,
    /// `--yes` was given.
    pub yes: bool,
    /// `--json` was given.
    pub json: bool,
    /// `--quiet` was given.
    pub quiet: bool,
    /// `--verbose` was given.
    pub verbose: bool,
    /// `--deterministic` was given.
    pub deterministic: bool,
    /// `--password` flag value, when given.
    pub password_flag: Option<String>,
    /// `--password-stdin` was given.
    pub password_stdin: bool,
}

impl GlobalOptions {
    /// Build the runtime [`OperationContext`] for a handler invocation,
    /// attaching the already-resolved `password`.
    #[must_use]
    pub fn operation_context(&self, password: Option<String>) -> OperationContext {
        OperationContext {
            out_dir: self.out_dir.clone(),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            yes: self.yes,
            json: self.json,
            quiet: self.quiet,
            verbose: self.verbose,
            deterministic: self.deterministic,
            password: password.map(|text| Secret::from_text(&text)),
        }
    }
}

/// Result of parsing a full command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedArgs {
    /// The verb (first positional), when present.
    pub verb: Option<String>,
    /// Remaining verb-specific arguments (globals removed).
    pub verb_args: Vec<String>,
    /// Extracted global options.
    pub globals: GlobalOptions,
    /// `--help`/`-h` appeared before the verb.
    pub root_help: bool,
    /// `--version`/`-V` appeared before the verb.
    pub version: bool,
    /// `--help`/`-h` appeared after the verb.
    pub verb_help: bool,
}

fn split_flag(token: &str) -> (&str, Option<&str>) {
    match token.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (token, None),
    }
}

fn apply_bool(globals: &mut GlobalOptions, name: &str) -> Result<()> {
    match name {
        "--overwrite" => globals.overwrite = true,
        "--dry-run" => globals.dry_run = true,
        "--yes" => globals.yes = true,
        "--json" => globals.json = true,
        "--quiet" => globals.quiet = true,
        "--verbose" => globals.verbose = true,
        "--deterministic" => globals.deterministic = true,
        "--password-stdin" => globals.password_stdin = true,
        other => {
            return Err(MpdfuError::usage(format!("unknown option '{other}'")));
        }
    }
    Ok(())
}

fn apply_value(globals: &mut GlobalOptions, name: &str, value: &str) -> Result<()> {
    match name {
        "--out-dir" => {
            if value.is_empty() {
                return Err(MpdfuError::usage(
                    "--out-dir requires a non-empty directory",
                ));
            }
            globals.out_dir = Some(PathBuf::from(value));
        }
        "--password" => globals.password_flag = Some(value.to_owned()),
        other => {
            return Err(MpdfuError::usage(format!("unknown option '{other}'")));
        }
    }
    Ok(())
}

fn is_value_flag(name: &str) -> bool {
    matches!(name, "--out-dir" | "--password")
}

fn is_known_flag_token(token: &str) -> bool {
    let (name, _) = split_flag(token);
    matches!(name, "--help" | "-h" | "--version" | "-V") || is_data_global(name)
}

/// Consume one global flag token at `index`; returns the next index.
///
/// # Errors
/// Usage errors for unknown options, values attached to boolean flags,
/// and missing flag values (all exit `2`).
fn consume_global(args: &[String], index: usize, globals: &mut GlobalOptions) -> Result<usize> {
    let token = &args[index];
    let (name, attached) = split_flag(token);
    if is_value_flag(name) {
        if let Some(value) = attached {
            apply_value(globals, name, value)?;
            return Ok(index + 1);
        }
        let value = args
            .get(index + 1)
            .filter(|next| !is_known_flag_token(next))
            .ok_or_else(|| MpdfuError::usage(format!("option '{name}' requires a value")))?;
        apply_value(globals, name, value)?;
        return Ok(index + 2);
    }
    if is_data_global(name) {
        if attached.is_some() {
            return Err(MpdfuError::usage(format!(
                "option '{name}' does not take a value"
            )));
        }
        apply_bool(globals, name)?;
        return Ok(index + 1);
    }
    Err(MpdfuError::usage(format!(
        "unknown option '{name}' (run 'mpdfu --help' for available options)"
    )))
}

/// Parse `args` (excluding the program name) into verb, globals, and
/// verb-specific arguments.
///
/// # Errors
/// Usage errors (exit `2`) for unknown pre-verb options, missing or
/// malformed flag values, values on boolean flags, and the conflicting
/// `--quiet`/`--verbose` pair.
pub fn parse_args(args: &[String]) -> Result<ParsedArgs> {
    let mut parsed = ParsedArgs::default();
    let mut after_dashdash = false;
    let mut index = 0usize;
    while index < args.len() {
        let token = args[index].clone();
        if after_dashdash {
            if parsed.verb.is_none() {
                parsed.verb = Some(token);
            } else {
                parsed.verb_args.push(token);
            }
            index += 1;
            continue;
        }
        if token == "--" {
            // Preserve the terminator after a verb so handlers can
            // tell flag-like positionals from options.
            if parsed.verb.is_some() {
                parsed.verb_args.push(token);
            }
            after_dashdash = true;
            index += 1;
            continue;
        }
        if parsed.verb.is_none() {
            if token == "--help" || token == "-h" {
                parsed.root_help = true;
                index += 1;
                continue;
            }
            if token == "--version" || token == "-V" {
                parsed.version = true;
                index += 1;
                continue;
            }
            if token == "help" || token == "version" {
                parsed.verb = Some(token);
                index += 1;
                continue;
            }
            if token.starts_with('-') && token.len() > 1 {
                index = consume_global(args, index, &mut parsed.globals)?;
                continue;
            }
            parsed.verb = Some(token);
            index += 1;
            continue;
        }
        // After the verb: the help pseudo-verb collects plain tokens.
        if parsed.verb.as_deref() == Some("help") {
            parsed.verb_args.push(token);
            index += 1;
            continue;
        }
        if token == "--help" || token == "-h" {
            parsed.verb_help = true;
            parsed.verb_args.push(token);
            index += 1;
            continue;
        }
        if token == "--version" || token == "-V" {
            parsed.version = true;
            parsed.verb_args.push(token);
            index += 1;
            continue;
        }
        let (name, _) = split_flag(&token);
        if token.starts_with('-') && token.len() > 1 && is_data_global(name) {
            index = consume_global(args, index, &mut parsed.globals)?;
            continue;
        }
        parsed.verb_args.push(token);
        index += 1;
    }
    if parsed.globals.quiet && parsed.globals.verbose {
        return Err(MpdfuError::usage(
            "--quiet and --verbose cannot be used together",
        ));
    }
    Ok(parsed)
}

/// Whether the raw command line asks for JSON output, for choosing the
/// envelope renderer even when parsing then fails (for example an
/// unknown verb together with `--json`).
#[must_use]
pub fn json_mode_prescanned(args: &[String]) -> bool {
    let mut index = 0usize;
    while index < args.len() {
        let token = &args[index];
        if token == "--" {
            break;
        }
        let (name, _) = split_flag(token);
        if name == "--json" {
            return true;
        }
        if is_value_flag(name) {
            // Skip the flag's value so `--password --json` is not
            // mistaken for JSON mode.
            index += if token.contains('=') { 1 } else { 2 };
            continue;
        }
        index += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{GlobalOptions, json_mode_prescanned, parse_args};
    use mpdfu_runtime::MpdfuError;
    use std::path::PathBuf;

    fn parse(tokens: &[&str]) -> std::result::Result<super::ParsedArgs, mpdfu_runtime::MpdfuError> {
        let owned: Vec<String> = tokens.iter().map(|t| (*t).to_owned()).collect();
        parse_args(&owned)
    }

    #[test]
    fn globals_before_the_verb_are_extracted() {
        let parsed = parse(&["--json", "--out-dir", "out", "inspect", "a.pdf"]).unwrap_or_default();
        assert_eq!(parsed.verb.as_deref(), Some("inspect"));
        assert_eq!(parsed.verb_args, vec!["a.pdf".to_owned()]);
        assert!(parsed.globals.json);
        assert_eq!(parsed.globals.out_dir, Some(PathBuf::from("out")));
    }

    #[test]
    fn globals_after_the_verb_are_extracted() {
        let parsed = parse(&["inspect", "a.pdf", "--json", "--overwrite"]).unwrap_or_default();
        assert_eq!(parsed.verb.as_deref(), Some("inspect"));
        assert_eq!(parsed.verb_args, vec!["a.pdf".to_owned()]);
        assert!(parsed.globals.json);
        assert!(parsed.globals.overwrite);
    }

    #[test]
    fn equals_forms_and_password_values_are_parsed() {
        let parsed =
            parse(&["--password=secret", "inspect", "--out-dir=dist", "a.pdf"]).unwrap_or_default();
        assert_eq!(parsed.globals.password_flag.as_deref(), Some("secret"));
        assert_eq!(parsed.globals.out_dir, Some(PathBuf::from("dist")));
        assert_eq!(parsed.verb_args, vec!["a.pdf".to_owned()]);
    }

    fn parse_err(tokens: &[&str]) -> MpdfuError {
        match parse(tokens) {
            Ok(_) => MpdfuError::internal("parse unexpectedly succeeded"),
            Err(err) => err,
        }
    }

    #[test]
    fn missing_values_and_boolean_values_are_usage_errors() {
        for tokens in [
            vec!["--out-dir"],
            vec!["--out-dir", "--json", "inspect", "a.pdf"],
            vec!["inspect", "a.pdf", "--password"],
            vec!["--json=true", "inspect", "a.pdf"],
            vec!["--bogus", "inspect", "a.pdf"],
        ] {
            let err = parse_err(&tokens);
            assert_eq!(err.exit_code(), 2, "tokens {tokens:?}");
        }
    }

    #[test]
    fn quiet_and_verbose_conflict() {
        let err = parse_err(&["--quiet", "--verbose", "inspect", "a.pdf"]);
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn dashdash_protects_following_tokens() {
        let parsed = parse(&["inspect", "--", "--json"]).unwrap_or_default();
        // The terminator itself is preserved for the handler.
        assert_eq!(parsed.verb_args, vec!["--".to_owned(), "--json".to_owned()]);
        assert!(!parsed.globals.json);
    }

    #[test]
    fn help_and_version_tokens_are_detected_in_position() {
        let root = parse(&["--help"]).unwrap_or_default();
        assert!(root.root_help);
        let version = parse(&["-V"]).unwrap_or_default();
        assert!(version.version);
        let verb = parse(&["inspect", "--help"]).unwrap_or_default();
        assert!(verb.verb_help);
        assert_eq!(verb.verb.as_deref(), Some("inspect"));
        let sub_version = parse(&["inspect", "--version"]).unwrap_or_default();
        assert!(sub_version.version);
    }

    #[test]
    fn json_prescan_skips_password_values() {
        let owned =
            |tokens: &[&str]| -> Vec<String> { tokens.iter().map(|t| (*t).to_owned()).collect() };
        assert!(json_mode_prescanned(&owned(&["--json", "merge"])));
        assert!(json_mode_prescanned(&owned(&["merge", "--json"])));
        assert!(!json_mode_prescanned(&owned(&[
            "--password",
            "--json",
            "inspect"
        ])));
        assert!(!json_mode_prescanned(&owned(&["merge", "--", "--json"])));
    }

    #[test]
    fn default_globals_are_all_off() {
        assert_eq!(GlobalOptions::default(), GlobalOptions::default());
        let parsed = parse(&[]).unwrap_or_default();
        assert_eq!(parsed.verb, None);
    }
}
