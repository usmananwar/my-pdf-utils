//! CLI handler module for the security verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here. `encrypt`, `decrypt`, and `permissions` parse their
//! verb-specific flags, build a [`SecurityRequest`], and run it through
//! the shared executor; `sign`, `verify`, and `clear` remain registered
//! stubs returning the uniform not-implemented usage error (exit `2`).
//! When `verify` is implemented it returns a completed negative result
//! with exit `1` (see the CLI contract docs).
//!
//! Password values are moved into zeroizing [`Secret`]s as soon as they are
//! parsed and are never echoed in errors or help text.

use std::path::PathBuf;

use mpdfu_engine::Permission;
use mpdfu_runtime::command::not_implemented_usage;
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};

use crate::encryption::{NoopObserver, PermissionEdits, SecurityRequest, execute_request};

/// Usage text for `encrypt` (also shown in `--help` and the grammar).
pub const ENCRYPT_USAGE: &str = concat!(
    "<INPUT> [--out <PATH>] [--user-password <PW>] [--owner-password <PW>] ",
    "[--allow-<PERM> | --deny-<PERM>]... ",
    "(permissions: print, modify, copy, annotate, fill-forms, assemble, high-quality-print; ",
    "extract is an alias of copy)"
);

/// Usage text for `decrypt`.
pub const DECRYPT_USAGE: &str = "<INPUT> [--out <PATH>]";

/// Usage text for `permissions`.
pub const PERMISSIONS_USAGE: &str = concat!(
    "<INPUT> [--out <PATH>] [--user-password <PW>] [--owner-password <PW>] ",
    "[--allow-<PERM> | --deny-<PERM>]... ",
    "(no permission flags inspects the document)"
);

/// Dispatch one security invocation to its verb handler.
///
/// # Errors
/// Parsing errors are usage errors (exit `2`); document failures follow
/// the runtime taxonomy (password exit `4`, unsupported exit `5`,
/// collision exit `6`, and so on). Stub verbs return the not-implemented
/// usage error.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "encrypt" => encrypt(invocation),
        "decrypt" => decrypt(invocation),
        "permissions" => permissions(invocation),
        "sign" | "verify" | "clear" => Err(not_implemented_usage(&invocation.verb)),
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the security domain"
        ))),
    }
}

fn encrypt(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_args(&invocation.args, Verb::Encrypt)?;
    let input = args.input;
    let request = SecurityRequest::Encrypt {
        input,
        output: args.out,
        user_password: args.user_password,
        owner_password: args.owner_password,
        permissions: args.permissions,
    };
    execute_request(&request, &invocation.context, &mut NoopObserver)
}

fn decrypt(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_args(&invocation.args, Verb::Decrypt)?;
    let request = SecurityRequest::Decrypt {
        input: args.input,
        output: args.out,
    };
    execute_request(&request, &invocation.context, &mut NoopObserver)
}

fn permissions(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_args(&invocation.args, Verb::Permissions)?;
    let request = SecurityRequest::Permissions {
        input: args.input,
        output: args.out,
        user_password: args.user_password,
        owner_password: args.owner_password,
        permissions: args.permissions,
    };
    execute_request(&request, &invocation.context, &mut NoopObserver)
}

/// Which verb is parsing (controls which flags are accepted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Encrypt,
    Decrypt,
    Permissions,
}

impl Verb {
    fn name(self) -> &'static str {
        match self {
            Self::Encrypt => "encrypt",
            Self::Decrypt => "decrypt",
            Self::Permissions => "permissions",
        }
    }
}

/// Parsed verb-specific arguments.
#[derive(Debug, Default)]
struct Args {
    input: PathBuf,
    out: Option<PathBuf>,
    user_password: Option<Secret>,
    owner_password: Option<Secret>,
    permissions: PermissionEdits,
}

/// Split `--name=value` into its parts.
fn split_flag(token: &str) -> (&str, Option<&str>) {
    match token.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (token, None),
    }
}

/// Consume the value of a flag, either inline (`--flag=value`) or from the
/// next token.
fn take_value<'a>(
    inline: Option<&'a str>,
    tokens: &'a [String],
    index: &mut usize,
    flag: &str,
    verb: Verb,
) -> Result<&'a str> {
    if let Some(value) = inline {
        return Ok(value);
    }
    *index += 1;
    tokens
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| missing_value(flag, verb))
}

fn missing_value(flag: &str, verb: Verb) -> MpdfuError {
    MpdfuError::usage(format!(
        "option '{flag}' for '{}' needs a value",
        verb.name()
    ))
}

fn unknown_option(flag: &str, verb: Verb) -> MpdfuError {
    MpdfuError::usage(format!(
        "unknown option '{flag}' for '{}' (run 'mpdfu {} --help')",
        verb.name(),
        verb.name()
    ))
}

/// Parse a permission name used after `--allow-`/`--deny-`.
fn permission_from_name(name: &str) -> Option<Permission> {
    match name {
        "print" => Some(Permission::Print),
        "modify" => Some(Permission::Modify),
        "copy" | "extract" => Some(Permission::Copy),
        "annotate" => Some(Permission::Annotate),
        "fill-forms" => Some(Permission::FillForms),
        "assemble" => Some(Permission::Assemble),
        "high-quality-print" => Some(Permission::HighQualityPrint),
        _ => None,
    }
}

fn parse_args(tokens: &[String], verb: Verb) -> Result<Args> {
    let mut args = Args::default();
    let mut input: Option<PathBuf> = None;
    let mut positional_only = false;
    let mut index = 0_usize;
    while let Some(token) = tokens.get(index) {
        if positional_only {
            set_input(&mut input, token, verb)?;
            index += 1;
            continue;
        }
        if token == "--" {
            positional_only = true;
            index += 1;
            continue;
        }
        let (flag, inline) = split_flag(token);
        match flag {
            "--out" => {
                let value = take_value(inline, tokens, &mut index, flag, verb)?;
                args.out = Some(PathBuf::from(value));
            }
            "--user-password" if verb != Verb::Decrypt => {
                let value = take_value(inline, tokens, &mut index, flag, verb)?;
                args.user_password = Some(Secret::from_text(value));
            }
            "--owner-password" if verb != Verb::Decrypt => {
                let value = take_value(inline, tokens, &mut index, flag, verb)?;
                args.owner_password = Some(Secret::from_text(value));
            }
            _ if verb != Verb::Decrypt && flag.starts_with("--allow-") => {
                let name = &flag["--allow-".len()..];
                let permission =
                    permission_from_name(name).ok_or_else(|| unknown_permission(name, verb))?;
                args.permissions.set(permission, true)?;
            }
            _ if verb != Verb::Decrypt && flag.starts_with("--deny-") => {
                let name = &flag["--deny-".len()..];
                let permission =
                    permission_from_name(name).ok_or_else(|| unknown_permission(name, verb))?;
                args.permissions.set(permission, false)?;
            }
            _ if flag.starts_with('-') && flag != "-" => {
                return Err(unknown_option(flag, verb));
            }
            _ => set_input(&mut input, token, verb)?,
        }
        index += 1;
    }
    args.input = input.ok_or_else(|| {
        MpdfuError::usage(format!(
            "'{}' needs an input document (run 'mpdfu {} --help')",
            verb.name(),
            verb.name()
        ))
    })?;
    Ok(args)
}

fn set_input(slot: &mut Option<PathBuf>, token: &str, verb: Verb) -> Result<()> {
    if slot.is_some() {
        return Err(MpdfuError::usage(format!(
            "'{}' takes exactly one input document (run 'mpdfu {} --help')",
            verb.name(),
            verb.name()
        )));
    }
    *slot = Some(PathBuf::from(token));
    Ok(())
}

fn unknown_permission(name: &str, verb: Verb) -> MpdfuError {
    MpdfuError::usage(format!(
        "unknown permission '{name}' for '{}'; use print, modify, copy (or extract), annotate, \
         fill-forms, assemble, or high-quality-print",
        verb.name()
    ))
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "encrypt",
        usage: ENCRYPT_USAGE,
        handler: dispatch,
    },
    VerbHandler {
        verb: "decrypt",
        usage: DECRYPT_USAGE,
        handler: dispatch,
    },
    VerbHandler {
        verb: "permissions",
        usage: PERMISSIONS_USAGE,
        handler: dispatch,
    },
    VerbHandler {
        verb: "sign",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "verify",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "clear",
        usage: "[ARGS]...",
        handler: dispatch,
    },
];

#[cfg(test)]
mod tests {
    use super::{HANDLERS, Verb, parse_args};
    use mpdfu_engine::Permission;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn expect_err(result: mpdfu_runtime::Result<super::Args>) -> mpdfu_runtime::MpdfuError {
        match result {
            Ok(_) => mpdfu_runtime::MpdfuError::internal("parsing unexpectedly succeeded"),
            Err(err) => err,
        }
    }

    #[test]
    fn handlers_cover_the_security_verbs() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(
            verbs,
            vec![
                "encrypt",
                "decrypt",
                "permissions",
                "sign",
                "verify",
                "clear"
            ]
        );
    }

    #[test]
    fn parses_passwords_and_permissions() -> TestResult<()> {
        let parsed = parse_args(
            &args(&[
                "in.pdf",
                "--out",
                "out.pdf",
                "--user-password",
                "u",
                "--owner-password=o",
                "--deny-copy",
                "--allow-extract",
            ]),
            Verb::Encrypt,
        );
        // --deny-copy and --allow-extract target the same permission.
        assert!(parsed.is_err());
        let parsed = parse_args(
            &args(&[
                "in.pdf",
                "--out=out.pdf",
                "--user-password",
                "u",
                "--owner-password=o",
                "--deny-copy",
                "--allow-print",
            ]),
            Verb::Encrypt,
        )?;
        assert_eq!(parsed.input, std::path::PathBuf::from("in.pdf"));
        assert_eq!(parsed.out, Some(std::path::PathBuf::from("out.pdf")));
        assert!(parsed.user_password.is_some());
        assert!(parsed.owner_password.is_some());
        let applied = parsed.permissions.apply(mpdfu_engine::PermissionSet::all());
        assert!(!applied.allows(Permission::Copy));
        assert!(applied.allows(Permission::Print));
        Ok(())
    }

    #[test]
    fn empty_password_value_is_explicit() -> TestResult<()> {
        let parsed = parse_args(&args(&["in.pdf", "--user-password="]), Verb::Encrypt)?;
        let secret = parsed.user_password.ok_or("password present")?;
        assert!(secret.expose().is_empty());
        Ok(())
    }

    #[test]
    fn positional_after_terminator_may_look_like_a_flag() -> TestResult<()> {
        let parsed = parse_args(&args(&["--", "--weird-name.pdf"]), Verb::Decrypt)?;
        assert_eq!(parsed.input, std::path::PathBuf::from("--weird-name.pdf"));
        Ok(())
    }

    #[test]
    fn errors_name_the_flag_but_never_the_value() {
        let err = expect_err(parse_args(
            &args(&["in.pdf", "--user-password", "sentinel-secret", "--nope"]),
            Verb::Encrypt,
        ));
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--nope"));
        assert!(!err.to_string().contains("sentinel-secret"));
        let err = expect_err(parse_args(
            &args(&["in.pdf", "--user-password"]),
            Verb::Encrypt,
        ));
        assert!(err.to_string().contains("--user-password"));
    }

    #[test]
    fn decrypt_rejects_password_and_permission_flags() {
        for token in ["--user-password", "--owner-password", "--deny-copy"] {
            let err = expect_err(parse_args(&args(&["in.pdf", token]), Verb::Decrypt));
            assert_eq!(err.exit_code(), 2, "{token}");
            assert!(!err.to_string().contains("sentinel"));
        }
    }

    #[test]
    fn input_is_required_and_singular() {
        assert!(parse_args(&args(&[]), Verb::Encrypt).is_err());
        assert!(parse_args(&args(&["a.pdf", "b.pdf"]), Verb::Encrypt).is_err());
    }
}
