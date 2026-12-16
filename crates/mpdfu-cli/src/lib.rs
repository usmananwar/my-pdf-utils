//! CLI frontend library (binary: `mpdfu`).
//!
//! This crate is the aggregation point for command registration: it lists
//! each domain's [`DomainRegistration`](mpdfu_runtime::DomainRegistration)
//! and turns the list into `--help` output and verb dispatch. A domain adds
//! a verb by extending its own `COMMANDS` table; this file only gains one
//! entry in [`DOMAINS`] (and one dispatch arm while domains are stubs).
//! Domain crates never depend on this crate.

use mpdfu_runtime::DomainRegistration;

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

/// Version line printed by `--version`.
#[must_use]
pub fn version_string() -> String {
    format!("mpdfu {}", env!("CARGO_PKG_VERSION"))
}

/// Help text printed by `--help`. Lists one line per registered verb.
#[must_use]
pub fn help_text() -> String {
    let mut text = String::from(
        "mpdfu - offline PDF utility command line (bootstrap build)\n\
         \n\
         Usage: mpdfu <COMMAND>\n\
         \n\
         Commands:\n",
    );
    for domain in DOMAINS {
        for command in domain.commands {
            text.push_str("  ");
            text.push_str(command.verb);
            for _ in command.verb.len()..10 {
                text.push(' ');
            }
            text.push(' ');
            text.push_str(command.about);
            text.push('\n');
        }
    }
    text.push_str(
        "\nOptions:\n  \
         -h, --help       Show this help\n  \
         -V, --version    Show version\n",
    );
    text
}

/// Execute the stub CLI. `args` excludes the program name.
///
/// Returns `(exit_code, output)`: `0` for help/version, `1` for a known verb
/// whose domain is still a stub, and `2` for an unknown verb.
#[must_use]
pub fn execute(args: &[String]) -> (u8, String) {
    let Some(first) = args.first() else {
        return (0, help_text());
    };
    match first.as_str() {
        "--help" | "-h" | "help" => (0, help_text()),
        "--version" | "-V" | "version" => (0, format!("{}\n", version_string())),
        verb => {
            if is_known_verb(verb) {
                (1, format!("mpdfu: {}\n", dispatch_stub(verb)))
            } else {
                (
                    2,
                    format!(
                        "mpdfu: unknown command '{verb}'\nRun 'mpdfu --help' for available commands.\n"
                    ),
                )
            }
        }
    }
}

/// Whether any registered domain provides `verb`.
fn is_known_verb(verb: &str) -> bool {
    DOMAINS
        .iter()
        .flat_map(|domain| domain.commands)
        .any(|command| command.verb == verb)
}

/// Dispatch a known verb to its (stub) domain handler and format the error.
fn dispatch_stub(verb: &str) -> String {
    let result = match verb {
        "pages" => mpdfu_pages::run_stub(verb),
        "edit" => mpdfu_editing::run_stub(verb),
        "convert" => mpdfu_conversion::run_stub(verb),
        "ocr" => mpdfu_ocr::run_stub(verb),
        "forms" => mpdfu_forms::run_stub(verb),
        "secure" => mpdfu_security::run_stub(verb),
        "batch" => mpdfu_batch::run_stub(verb),
        _ => Err(mpdfu_runtime::not_implemented("unknown verb")),
    };
    match result {
        Ok(()) => String::new(),
        Err(err) => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{DOMAINS, execute, help_text, version_string};

    #[test]
    fn version_string_names_the_binary() {
        assert!(version_string().starts_with("mpdfu "));
    }

    #[test]
    fn help_lists_every_registered_verb() {
        let help = help_text();
        for domain in DOMAINS {
            for command in domain.commands {
                assert!(
                    help.contains(command.verb),
                    "help missing verb {}",
                    command.verb
                );
                assert!(
                    help.contains(command.about),
                    "help missing about for {}",
                    command.verb
                );
            }
        }
    }

    #[test]
    fn help_and_version_exit_zero() {
        assert_eq!(execute(&["--help".to_owned()]).0, 0);
        assert_eq!(execute(&["--version".to_owned()]).0, 0);
        assert_eq!(execute(&[]).0, 0);
    }

    #[test]
    fn known_verb_exits_nonzero_with_not_implemented() {
        let (code, output) = execute(&["pages".to_owned()]);
        assert_eq!(code, 1);
        assert!(output.contains("not implemented"));
    }

    #[test]
    fn unknown_verb_exits_two() {
        let (code, output) = execute(&["no-such-verb".to_owned()]);
        assert_eq!(code, 2);
        assert!(output.contains("unknown command"));
    }

    #[test]
    fn verbs_are_unique_across_domains() {
        let mut verbs: Vec<&str> = DOMAINS
            .iter()
            .flat_map(|domain| domain.commands.iter().map(|command| command.verb))
            .collect();
        verbs.sort_unstable();
        verbs.dedup();
        let total: usize = DOMAINS.iter().map(|domain| domain.commands.len()).sum();
        assert_eq!(verbs.len(), total);
    }
}
