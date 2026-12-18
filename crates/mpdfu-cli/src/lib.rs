//! CLI frontend library (binary: `mpdfu`).
//!
//! This crate owns the public command contract: the stable 26-verb
//! grammar, global flags, the JSON envelope, exit codes, password
//! precedence, and dispatch to domain handlers. Domain crates own
//! their verbs: each publishes a `COMMANDS` registration and a
//! `HANDLERS` table (see `mpdfu_runtime::command`), and this crate
//! aggregates one table per domain — adding a verb inside a domain
//! needs no new frontend dispatch code. Only `inspect` is implemented
//! in this build; the other verbs are registered stubs that exit `2`
//! with a clear not-implemented message. See the crate README for the
//! full contract and the recipe for feature workers.

/// JSON envelope, structured errors, and the exit-code table.
pub mod envelope;
/// Root and per-verb help text plus the grammar snapshot builder.
pub mod help;
/// Command-line parsing of global flags and the verb.
pub mod parser;
/// Execution core: password resolution, dispatch, and rendering.
pub mod run;

use mpdfu_runtime::{DomainRegistration, VerbHandler};
use serde_json::Value;

pub use envelope::{CliError, JsonEnvelope, exit_code_for_error};
pub use parser::{GlobalFlagSpec, GlobalOptions, ParsedArgs};
pub use run::{PasswordResolver, run_io, run_io_with_handlers};

/// Every domain registration aggregated by the CLI frontend, in menu order.
pub const DOMAINS: &[DomainRegistration] = &[
    mpdfu_pages::REGISTRATION,
    mpdfu_editing::REGISTRATION,
    mpdfu_conversion::REGISTRATION,
    mpdfu_ocr::REGISTRATION,
    mpdfu_forms::REGISTRATION,
    mpdfu_security::REGISTRATION,
    mpdfu_batch::REGISTRATION,
];

/// Domain handler tables aggregated by the frontend, one entry per
/// domain (never one entry per verb).
pub const HANDLER_TABLES: &[&[VerbHandler]] = &[
    mpdfu_pages::HANDLERS,
    mpdfu_editing::HANDLERS,
    mpdfu_conversion::HANDLERS,
    mpdfu_ocr::HANDLERS,
    mpdfu_forms::HANDLERS,
    mpdfu_security::HANDLERS,
    mpdfu_batch::HANDLERS,
];

/// The stable top-level verb grammar, in documented order.
pub const VERB_ORDER: &[&str] = &[
    "inspect",
    "merge",
    "split",
    "extract",
    "rotate",
    "mix",
    "image2pdf",
    "scan",
    "convert",
    "ocr",
    "compress",
    "watermark",
    "header-footer",
    "page-numbers",
    "insert",
    "form",
    "redact",
    "encrypt",
    "decrypt",
    "permissions",
    "sign",
    "verify",
    "clear",
    "batch",
    "flatten",
    "langpack",
];

/// Verbs already implemented in this build (all others are stubs).
pub const IMPLEMENTED_VERBS: &[&str] = &[
    "inspect",
    "merge",
    "split",
    "extract",
    "rotate",
    "mix",
    "image2pdf",
    "scan",
    "convert",
    "compress",
    "redact",
    "watermark",
    "header-footer",
    "page-numbers",
    "insert",
    "form",
    "flatten",
    "encrypt",
    "decrypt",
    "permissions",
    "sign",
    "verify",
    "clear",
    "batch",
    "ocr",
    "langpack",
];

/// Flattened handler table across every domain, in aggregation order.
#[must_use]
pub fn all_handlers() -> Vec<VerbHandler> {
    let mut handlers = Vec::new();
    for table in HANDLER_TABLES {
        handlers.extend(*table);
    }
    handlers
}

/// Every registered verb across all domains, in registration order.
#[must_use]
pub fn registered_verbs() -> Vec<&'static str> {
    DOMAINS
        .iter()
        .flat_map(|domain| domain.commands.iter().map(|command| command.verb))
        .collect()
}

/// Source commit recorded at build time (`unknown` outside a checkout).
#[must_use]
pub fn build_commit() -> &'static str {
    env!("MPDFU_BUILD_COMMIT")
}

/// Version text printed by `--version`: the package version on the
/// first line, followed by build information.
#[must_use]
pub fn version_string() -> String {
    format!(
        "mpdfu {}\ncommit: {}\nfeatures: none\n",
        env!("CARGO_PKG_VERSION"),
        build_commit()
    )
}

/// Help text printed by `--help` (delegates to [`help::root_help_text`]).
#[must_use]
pub fn help_text() -> String {
    help::root_help_text()
}

/// Help text for one verb (delegates to [`help::verb_help_text`]).
#[must_use]
pub fn verb_help_text(verb: &str) -> Option<String> {
    help::verb_help_text(verb)
}

/// The stable grammar snapshot value (delegates to
/// [`help::grammar_json`]); compared against `cli-grammar.json` in tests.
#[must_use]
pub fn grammar_json() -> Value {
    help::grammar_json()
}

/// Legacy convenience runner used by older tests and embeddings.
///
/// Runs with the process environment, an empty non-terminal stdin (so
/// it can never prompt or hang), and returns the exit code plus the
/// combined stdout and stderr text. Prefer [`run_io`] for separated
/// streams and real stdin handling.
#[must_use]
pub fn execute(args: &[String]) -> (u8, String) {
    let env_lookup = |key: &str| std::env::var(key).ok();
    let mut stdin = std::io::Cursor::new(Vec::<u8>::new());
    let mut stdout: Vec<u8> = Vec::new();
    let mut stderr: Vec<u8> = Vec::new();
    let code = run_io(
        args,
        &env_lookup,
        &mut stdin,
        false,
        &mut stdout,
        &mut stderr,
    );
    let mut combined = String::from_utf8_lossy(&stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&stderr));
    (code, combined)
}

#[cfg(test)]
mod tests {
    use super::{
        DOMAINS, HANDLER_TABLES, IMPLEMENTED_VERBS, VERB_ORDER, all_handlers, execute,
        registered_verbs, version_string,
    };

    #[test]
    fn version_first_line_is_the_package_version() {
        let text = version_string();
        let first = text.lines().next().unwrap_or_default();
        assert_eq!(first, format!("mpdfu {}", env!("CARGO_PKG_VERSION")));
        assert!(text.contains("commit:"));
    }

    #[test]
    fn grammar_has_exactly_the_26_verbs_without_duplicates() {
        assert_eq!(VERB_ORDER.len(), 26);
        let mut sorted = VERB_ORDER.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 26);
        let registered = registered_verbs();
        assert_eq!(registered.len(), 26);
        for verb in VERB_ORDER {
            assert!(registered.contains(verb), "verb {verb} not registered");
        }
        for verb in &registered {
            assert!(VERB_ORDER.contains(verb), "unexpected verb {verb}");
        }
    }

    #[test]
    fn every_registered_verb_has_exactly_one_handler() {
        let handlers = all_handlers();
        assert_eq!(handlers.len(), registered_verbs().len());
        for verb in VERB_ORDER {
            let count = handlers.iter().filter(|h| h.verb == *verb).count();
            assert_eq!(count, 1, "verb {verb} handler count");
        }
        // Handler tables mirror the registrations domain by domain.
        assert_eq!(HANDLER_TABLES.len(), DOMAINS.len());
        for (domain, table) in DOMAINS.iter().zip(HANDLER_TABLES.iter()) {
            let handler_verbs: Vec<&str> = table.iter().map(|h| h.verb).collect();
            let command_verbs: Vec<&str> = domain.commands.iter().map(|c| c.verb).collect();
            assert_eq!(handler_verbs, command_verbs, "domain {}", domain.domain);
        }
    }

    #[test]
    fn implemented_verbs_are_registered() {
        for verb in IMPLEMENTED_VERBS {
            assert!(VERB_ORDER.contains(verb));
        }
    }

    #[test]
    fn legacy_execute_reports_help_and_unknown_verbs() {
        let (code, output) = execute(&["--help".to_owned()]);
        assert_eq!(code, 0);
        assert!(output.contains("inspect"));
        let (code, output) = execute(&["no-such-verb".to_owned()]);
        assert_eq!(code, 2);
        assert!(output.contains("unknown command"));
    }
}
