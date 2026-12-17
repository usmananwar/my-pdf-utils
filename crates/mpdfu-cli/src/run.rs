//! Command execution core: password resolution, handler dispatch with
//! one interactive-password retry, and stdout/stderr rendering.
//!
//! Everything is parameterised over the environment lookup, stdin, and
//! the output writers so tests can inject an environment map and a
//! reader (including a closed stdin) without touching process-global
//! state or risking a hang.

use std::io::{Read, Write};

use mpdfu_runtime::error::PasswordReason;
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, VerbHandler};

use crate::envelope::{JsonEnvelope, completed_exit_code};
use crate::help::{root_help_text, verb_help_text};
use crate::parser::{GlobalOptions, json_mode_prescanned, parse_args};
use crate::{HANDLER_TABLES, version_string};

/// Resolves the document password from the documented sources, in
/// precedence order: `--password` flag, then the `MPDFU_PASSWORD`
/// environment variable, then `--password-stdin`, then (only when stdin
/// is a terminal and a handler reports a password is required) an
/// interactive prompt. [`Self::resolve_initial`] reads stdin at most
/// once, and only for the explicit `--password-stdin` source, so a
/// closed or piped stdin never blocks and never prompts.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean tracks one independent password-source state"
)]
pub struct PasswordResolver<'a> {
    flag_value: Option<String>,
    env_lookup: &'a dyn Fn(&str) -> Option<String>,
    stdin_flag: bool,
    stdin: &'a mut dyn Read,
    stdin_is_tty: bool,
    stdin_read: bool,
    stdin_password: Option<String>,
    prompt_attempted: bool,
    initial_present: bool,
}

impl<'a> PasswordResolver<'a> {
    /// Build a resolver from the parsed globals and injected sources.
    #[must_use]
    pub fn new(
        globals: &GlobalOptions,
        env_lookup: &'a dyn Fn(&str) -> Option<String>,
        stdin: &'a mut dyn Read,
        stdin_is_tty: bool,
    ) -> Self {
        Self {
            flag_value: globals.password_flag.clone(),
            env_lookup,
            stdin_flag: globals.password_stdin,
            stdin,
            stdin_is_tty,
            stdin_read: false,
            stdin_password: None,
            prompt_attempted: false,
            initial_present: false,
        }
    }

    /// Resolve the password from the non-interactive sources.
    #[must_use]
    pub fn resolve_initial(&mut self) -> Option<String> {
        let resolved = if let Some(flag) = &self.flag_value {
            Some(flag.clone())
        } else {
            (self.env_lookup)(crate::parser::PASSWORD_ENV).filter(|env_value| !env_value.is_empty())
        };
        let resolved = match resolved {
            Some(value) => Some(value),
            None if self.stdin_flag => self.read_stdin_password(),
            None => None,
        };
        self.initial_present = resolved.is_some();
        resolved
    }

    fn read_stdin_password(&mut self) -> Option<String> {
        if self.stdin_read {
            return self.stdin_password.clone();
        }
        self.stdin_read = true;
        self.stdin_password = read_password_line(&mut *self.stdin);
        self.stdin_password.clone()
    }

    /// Whether an interactive prompt is available on retry.
    #[must_use]
    pub fn can_prompt(&self) -> bool {
        self.stdin_is_tty
            && !self.stdin_flag
            && !self.stdin_read
            && !self.prompt_attempted
            && !self.initial_present
    }

    /// Prompt on `stderr` and read one line from stdin.
    ///
    /// Returns `None` without touching stdin when prompting is not
    /// available (non-terminal stdin, `--password-stdin` already asked
    /// for stdin input, a password was already supplied, or a prompt
    /// already happened). The prompt text never contains the password,
    /// and the returned value must never be logged.
    #[must_use]
    pub fn prompt_for_password(&mut self, stderr: &mut dyn Write) -> Option<String> {
        if !self.can_prompt() {
            return None;
        }
        self.prompt_attempted = true;
        if !write_text(stderr, "Password: ") {
            return None;
        }
        read_password_line(&mut *self.stdin)
    }
}

fn read_password_line(reader: &mut dyn Read) -> Option<String> {
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let mut byte = [0_u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                bytes.push(byte[0]);
                if bytes.len() >= 8192 {
                    break;
                }
            }
            Err(_) => return None,
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.is_empty() {
        None
    } else {
        String::from_utf8(bytes).ok()
    }
}

fn write_text(writer: &mut dyn Write, text: &str) -> bool {
    writer.write_all(text.as_bytes()).is_ok() && writer.flush().is_ok()
}

fn find_handler(tables: &[&[VerbHandler]], verb: &str) -> Option<mpdfu_runtime::CommandFn> {
    for table in tables {
        for handler in *table {
            if handler.verb == verb {
                return Some(handler.handler);
            }
        }
    }
    None
}

/// Run a command line against a caller-supplied handler table.
///
/// This is the test/contract seam: tests inject handlers that exercise
/// the exit-code mapping and the dry-run/overwrite context without
/// shipping fake user-facing verbs. Production uses
/// [`HANDLER_TABLES`] via [`run_io`].
pub fn run_io_with_handlers(
    args: &[String],
    handlers: &[VerbHandler],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn Read,
    stdin_is_tty: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let tables: &[&[VerbHandler]] = &[handlers];
    run_core(
        args,
        tables,
        env_lookup,
        stdin,
        stdin_is_tty,
        stdout,
        stderr,
    )
}

/// Run a command line against the production domain handler tables.
pub fn run_io(
    args: &[String],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn Read,
    stdin_is_tty: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    run_core(
        args,
        HANDLER_TABLES,
        env_lookup,
        stdin,
        stdin_is_tty,
        stdout,
        stderr,
    )
}

#[allow(
    clippy::too_many_lines,
    reason = "linear parse, meta-command, password, dispatch, and render pipeline"
)]
fn run_core(
    args: &[String],
    tables: &[&[VerbHandler]],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn Read,
    stdin_is_tty: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let json_prescanned = json_mode_prescanned(args);
    let parsed = match parse_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            return emit_error(None, &err, json_prescanned, stdout, stderr);
        }
    };
    let globals = &parsed.globals;

    if parsed.version {
        let mut text = version_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        return if write_text(stdout, &text) { 0 } else { 9 };
    }
    if parsed.root_help {
        return if write_text(stdout, &root_help_text()) {
            0
        } else {
            9
        };
    }

    // `help` / `version` pseudo-verbs (word forms).
    if parsed.verb.as_deref() == Some("help") {
        let json = globals.json || json_prescanned;
        let help_target = parsed
            .verb_args
            .iter()
            .find(|arg| arg.as_str() != "--")
            .map(String::as_str);
        return match help_target {
            None | Some("--help" | "-h") => {
                if write_text(stdout, &root_help_text()) {
                    0
                } else {
                    9
                }
            }
            Some(target) => match verb_help_text(target) {
                Some(text) => {
                    if write_text(stdout, &text) {
                        0
                    } else {
                        9
                    }
                }
                None => emit_error(
                    None,
                    &MpdfuError::usage(format!("unknown command '{target}'")),
                    json,
                    stdout,
                    stderr,
                ),
            },
        };
    }
    if parsed.verb.as_deref() == Some("version") {
        if parsed.verb_args.is_empty() {
            let mut text = version_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            return if write_text(stdout, &text) { 0 } else { 9 };
        }
        return emit_error(
            None,
            &MpdfuError::usage("version takes no arguments"),
            globals.json,
            stdout,
            stderr,
        );
    }

    if parsed.verb_help {
        let verb = parsed.verb.clone().unwrap_or_default();
        return match verb_help_text(&verb) {
            Some(text) => {
                if write_text(stdout, &text) {
                    0
                } else {
                    9
                }
            }
            None => emit_error(
                None,
                &MpdfuError::usage(format!("unknown command '{verb}'")),
                globals.json || json_prescanned,
                stdout,
                stderr,
            ),
        };
    }

    let Some(verb) = parsed.verb.clone() else {
        // No command at all: usage. Human mode shows root help on
        // stderr; JSON mode shows the error envelope on stdout.
        if globals.json {
            return emit_error(
                None,
                &MpdfuError::usage("missing command (run 'mpdfu --help' for available commands)"),
                true,
                stdout,
                stderr,
            );
        }
        let _written = write_text(stderr, &root_help_text());
        return 2;
    };

    let handler = find_handler(tables, &verb);
    let registered = crate::help::lookup_command(&verb).is_some();
    if handler.is_none() && !registered {
        return emit_error(
            None,
            &MpdfuError::usage(format!(
                "unknown command '{verb}' (run 'mpdfu --help' for available commands)"
            )),
            globals.json,
            stdout,
            stderr,
        );
    }
    let Some(handler) = handler else {
        return emit_error(
            Some(verb.clone()),
            &MpdfuError::internal(format!(
                "command '{verb}' is registered but has no handler in this build"
            )),
            globals.json,
            stdout,
            stderr,
        );
    };

    let mut resolver = PasswordResolver::new(globals, env_lookup, stdin, stdin_is_tty);
    let initial_password = resolver.resolve_initial();
    let context = globals.operation_context(initial_password);
    if globals.verbose {
        let _written = write_text(stderr, &format!("mpdfu {verb}\n"));
    }
    let invocation =
        CommandInvocation::new(verb.clone(), parsed.verb_args.clone(), context.clone());
    let mut result = handler(&invocation);
    if let Err(err) = &result {
        let needs_password = matches!(
            err,
            MpdfuError::Password {
                reason: PasswordReason::Required,
                ..
            }
        );
        if needs_password && resolver.can_prompt() {
            if let Some(password) = resolver.prompt_for_password(stderr) {
                let mut retry_context = context.clone();
                retry_context.password = Some(Secret::from_text(&password));
                let retry =
                    CommandInvocation::new(verb.clone(), parsed.verb_args.clone(), retry_context);
                result = handler(&retry);
            }
        }
    }

    match result {
        Ok(outcome) => emit_success(&verb, &outcome, globals, stdout, stderr),
        Err(err) => emit_error(Some(verb), &err, globals.json, stdout, stderr),
    }
}

fn emit_success(
    verb: &str,
    outcome: &CommandOutcome,
    globals: &GlobalOptions,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let code = completed_exit_code(outcome).unwrap_or(0);
    if globals.json {
        let envelope = JsonEnvelope::completed(verb.to_owned(), outcome, code);
        let text = match envelope.to_json_string() {
            Ok(text) => format!("{text}\n"),
            Err(err) => {
                let _written = write_text(stderr, &format!("error: {err}\n"));
                return err.exit_code();
            }
        };
        if write_text(stdout, &text) { code } else { 9 }
    } else {
        if !globals.quiet {
            for warning in &outcome.warnings {
                let _written = write_text(stderr, &format!("warning: {warning}\n"));
            }
        }
        let mut text = if outcome.detail.is_empty() {
            outcome.summary.clone()
        } else {
            outcome.detail.clone()
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        if write_text(stdout, &text) { code } else { 9 }
    }
}

fn emit_error(
    command: Option<String>,
    err: &MpdfuError,
    json: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let code = err.exit_code();
    if json {
        let envelope = JsonEnvelope::error(command, err);
        match envelope.to_json_string() {
            Ok(text) => {
                let _written = write_text(stdout, &format!("{text}\n"));
            }
            Err(_) => {
                let _written = write_text(stderr, &format!("error: {err}\n"));
            }
        }
    } else {
        let _written = write_text(stderr, &format!("error: {err}\n"));
    }
    code
}

#[cfg(test)]
mod tests {
    use super::PasswordResolver;
    use crate::parser::GlobalOptions;
    use std::io::Cursor;

    fn no_env(_key: &str) -> Option<String> {
        None
    }

    #[test]
    fn flag_beats_env_beats_stdin() {
        let mut globals = GlobalOptions {
            password_flag: Some("flag-pass".to_owned()),
            password_stdin: true,
            ..GlobalOptions::default()
        };
        let env = |_: &str| Some("env-pass".to_owned());
        let mut stdin = Cursor::new(b"stdin-pass\n".to_vec());
        let mut resolver = PasswordResolver::new(&globals, &env, &mut stdin, false);
        assert_eq!(resolver.resolve_initial().as_deref(), Some("flag-pass"));

        globals.password_flag = None;
        let mut stdin = Cursor::new(b"stdin-pass\n".to_vec());
        let mut resolver = PasswordResolver::new(&globals, &env, &mut stdin, false);
        assert_eq!(resolver.resolve_initial().as_deref(), Some("env-pass"));

        let empty_env = no_env;
        let mut stdin = Cursor::new(b"stdin-pass\n".to_vec());
        let mut resolver = PasswordResolver::new(&globals, &empty_env, &mut stdin, false);
        assert_eq!(resolver.resolve_initial().as_deref(), Some("stdin-pass"));
    }

    #[test]
    fn closed_stdin_resolves_to_no_password_without_hanging() {
        let globals = GlobalOptions {
            password_stdin: true,
            ..GlobalOptions::default()
        };
        let mut stdin = Cursor::new(Vec::<u8>::new());
        let mut resolver = PasswordResolver::new(&globals, &no_env, &mut stdin, false);
        assert_eq!(resolver.resolve_initial(), None);
        let mut sink: Vec<u8> = Vec::new();
        assert_eq!(resolver.prompt_for_password(&mut sink), None);
        assert!(sink.is_empty(), "non-TTY stdin must never prompt");
    }

    #[test]
    fn prompt_requires_a_terminal_and_no_prior_source() {
        let globals = GlobalOptions::default();
        let mut stdin = Cursor::new(b"typed-pass\n".to_vec());
        let mut sink: Vec<u8> = Vec::new();
        let mut resolver = PasswordResolver::new(&globals, &no_env, &mut stdin, true);
        assert!(resolver.can_prompt());
        assert_eq!(
            resolver.prompt_for_password(&mut sink).as_deref(),
            Some("typed-pass")
        );
        let prompt = String::from_utf8_lossy(&sink);
        assert!(prompt.contains("Password:"));
        assert!(
            !prompt.contains("typed-pass"),
            "prompt must not echo the password"
        );
        // A second prompt is refused.
        assert_eq!(resolver.prompt_for_password(&mut sink), None);
    }
}
