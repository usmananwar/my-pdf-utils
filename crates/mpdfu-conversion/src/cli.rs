//! CLI handler module for the conversion verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here. Every verb in this domain is a registered stub for
//! now: [`dispatch`] returns the uniform not-implemented usage error
//! (exit `2`) until the feature work lands in this file, at which point
//! each arm gains its own parsing and behaviour without any frontend or
//! cross-domain edit.

use mpdfu_runtime::command::not_implemented_usage;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};

/// Dispatch one conversion invocation to its verb handler.
///
/// # Errors
/// Currently always the not-implemented usage error (exit `2`) for this
/// domain's verbs, and a usage error for anything else.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "image2pdf" | "scan" | "convert" => Err(not_implemented_usage(&invocation.verb)),
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the conversion domain"
        ))),
    }
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "image2pdf",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "scan",
        usage: "[ARGS]...",
        handler: dispatch,
    },
    VerbHandler {
        verb: "convert",
        usage: "[ARGS]...",
        handler: dispatch,
    },
];

#[cfg(test)]
mod tests {
    use super::{HANDLERS, dispatch};
    use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext};

    #[test]
    fn handlers_cover_the_conversion_verbs() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(verbs, vec!["image2pdf", "scan", "convert"]);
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
