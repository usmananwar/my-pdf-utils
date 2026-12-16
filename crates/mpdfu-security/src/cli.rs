//! CLI handler module for the security verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here. Every verb in this domain is a registered stub for
//! now: [`dispatch`] returns the uniform not-implemented usage error
//! (exit `2`) until the feature work lands in this file, at which point
//! each arm gains its own parsing and behaviour without any frontend or
//! cross-domain edit. When `verify` is implemented it returns a
//! completed negative result with exit `1` (see the CLI contract docs).

use mpdfu_runtime::command::not_implemented_usage;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};

/// Dispatch one security invocation to its verb handler.
///
/// # Errors
/// Currently always the not-implemented usage error (exit `2`) for this
/// domain's verbs, and a usage error for anything else.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "encrypt" | "decrypt" | "permissions" | "sign" | "verify" | "clear" => {
            Err(not_implemented_usage(&invocation.verb))
        }
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the security domain"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "encrypt",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "decrypt",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "permissions",
        usage: "[ARGS]...",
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
    use super::{HANDLERS, dispatch};
    use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext};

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
        for verb in verbs {
            let invocation = CommandInvocation::new(verb, Vec::new(), OperationContext::new());
            let err = match dispatch(&invocation) {
                Ok(_) => MpdfuError::internal("stub verb unexpectedly succeeded"),
                Err(err) => err,
            };
            assert_eq!(err.exit_code(), 2, "stub verb {verb}");
            assert!(err.to_string().contains("not implemented yet"));
        }
    }
}
