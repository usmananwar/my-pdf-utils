//! The `--json` envelope and the central error-to-exit-code mapping.
//!
//! In JSON mode stdout carries exactly one [`JsonEnvelope`] object;
//! progress, logs, and prompts go to stderr. Failures produce the same
//! envelope shape with `ok: false`, a `null` result, and structured
//! [`CliError`] objects, so scripts never have to parse prose.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use mpdfu_runtime::error::PasswordReason;
use mpdfu_runtime::{CommandOutcome, MpdfuError};

/// Schema version emitted in every JSON envelope.
pub const SCHEMA_VERSION: u32 = 1;

/// The documented exit-code table: `(code, meaning)` for codes `0`–`9`.
pub const EXIT_CODES: &[(u8, &str)] = &[
    (0, "success"),
    (1, "completed verification with a negative result"),
    (2, "usage (including not implemented yet)"),
    (3, "missing or unreadable input"),
    (4, "password required or incorrect"),
    (5, "unsupported or corrupt input"),
    (6, "output collision"),
    (7, "batch completed with item failures"),
    (8, "cancelled"),
    (9, "internal error"),
];

/// Password environment variable name (re-exported from the parser).
pub const PASSWORD_ENV_VAR: &str = crate::parser::PASSWORD_ENV;

/// Reserved key in a handler's structured `data` for a *completed* run whose
/// process exit code is non-zero (batch item failures use `7`, cancellation
/// uses `8`). The handler still returns a successful outcome; the frontend
/// renders one envelope with `ok: false` and this code.
pub const DATA_EXIT_CODE_KEY: &str = "exit_code";
/// Reserved `data` key for the structured category of that completion.
pub const DATA_ERROR_CATEGORY_KEY: &str = "error_category";
/// Reserved `data` key for the plain-language message of that completion.
pub const DATA_ERROR_MESSAGE_KEY: &str = "error_message";

/// Non-zero completion code requested by a handler, when present and valid.
#[must_use]
pub fn completed_exit_code(outcome: &CommandOutcome) -> Option<u8> {
    let data = outcome.data.as_ref()?;
    let value = data.get(DATA_EXIT_CODE_KEY)?.as_u64()?;
    u8::try_from(value).ok().filter(|code| *code != 0)
}

/// Central mapping from a runtime error to its process exit code.
///
/// Delegates to the runtime taxonomy ([`MpdfuError::exit_code`]); this
/// is the single place the CLI consults, and every code `0`–`9` is
/// exercised by the exit-matrix tests.
#[must_use]
pub fn exit_code_for_error(err: &MpdfuError) -> u8 {
    err.exit_code()
}

/// Structured error object inside the JSON envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CliError {
    /// Stable category name (for example `password`).
    pub category: String,
    /// Process exit code for this error (`1`–`9`).
    pub exit_code: u8,
    /// Plain-language message (the same text human mode prints).
    pub message: String,
    /// Related file path, when the error names one.
    pub file: Option<String>,
    /// Underlying cause, when known.
    pub cause: Option<String>,
    /// Suggested next step, when known.
    pub next_step: Option<String>,
}

impl CliError {
    /// Convert a runtime error into its structured envelope form.
    #[must_use]
    pub fn from_error(err: &MpdfuError) -> Self {
        let (file, cause, next_step) = structured_fields(err);
        Self {
            category: err.category().as_str().to_owned(),
            exit_code: err.exit_code(),
            message: err.to_string(),
            file,
            cause,
            next_step,
        }
    }
}

fn structured_fields(err: &MpdfuError) -> (Option<String>, Option<String>, Option<String>) {
    match err {
        MpdfuError::NotImplemented { .. } => (
            None,
            None,
            Some("this operation is not available in this build".to_owned()),
        ),
        MpdfuError::InvalidInput { .. } => (None, None, None),
        MpdfuError::Io(io_err) => (
            None,
            Some(io_err.to_string()),
            Some("retry the operation; if it keeps failing, report the problem".to_owned()),
        ),
        MpdfuError::VerificationNegative { action, .. }
        | MpdfuError::Unsupported { action, .. }
        | MpdfuError::BatchPartialFailure { action, .. }
        | MpdfuError::Cancelled { action, .. }
        | MpdfuError::Internal { action, .. } => (None, None, Some(action.clone())),
        MpdfuError::InputUnavailable {
            path,
            cause,
            action,
        } => (
            Some(path.display().to_string()),
            Some(cause.clone()),
            Some(action.clone()),
        ),
        MpdfuError::Password { reason, path } => {
            let next_step = match reason {
                PasswordReason::Required => {
                    "provide the password with --password, MPDFU_PASSWORD, or --password-stdin"
                        .to_owned()
                }
                PasswordReason::Incorrect => "check the password and try again".to_owned(),
            };
            (
                path.as_ref().map(|p| p.display().to_string()),
                None,
                Some(next_step),
            )
        }
        MpdfuError::OutputCollision { candidate, remedy } => (
            Some(candidate.display().to_string()),
            None,
            Some(remedy.clone()),
        ),
    }
}

/// The single structured object emitted on stdout in `--json` mode.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JsonEnvelope {
    /// Envelope schema version (currently `1`).
    pub schema_version: u32,
    /// Whether the command succeeded (exit code `0`).
    pub ok: bool,
    /// Verb that ran, or `null` when parsing failed before a verb.
    pub command: Option<String>,
    /// Process exit code for this run (`0`–`9`).
    pub exit_code: u8,
    /// Input paths the handler used.
    pub inputs: Vec<String>,
    /// Output paths written (or planned, in dry-run mode).
    pub outputs: Vec<String>,
    /// Non-fatal warnings.
    pub warnings: Vec<String>,
    /// Structured errors; empty on success.
    pub errors: Vec<CliError>,
    /// Structured result data, or `null` on failure / when none applies.
    pub result: Value,
}

impl JsonEnvelope {
    /// Success envelope for a handler [`CommandOutcome`].
    #[must_use]
    pub fn success(command: impl Into<String>, outcome: &CommandOutcome) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ok: true,
            command: Some(command.into()),
            exit_code: 0,
            inputs: path_strings(&outcome.inputs),
            outputs: path_strings(&outcome.outputs),
            warnings: outcome.warnings.clone(),
            errors: Vec::new(),
            result: outcome.data.clone().unwrap_or(Value::Null),
        }
    }

    /// Envelope for a handler that completed its work but reports a non-zero
    /// process exit code. Exactly one envelope is still emitted on stdout;
    /// `errors` carries the structured completion reason so scripts can use
    /// the same field layout as a failure.
    #[must_use]
    pub fn completed(command: impl Into<String>, outcome: &CommandOutcome, exit_code: u8) -> Self {
        let mut envelope = Self::success(command, outcome);
        envelope.ok = exit_code == 0;
        envelope.exit_code = exit_code;
        if exit_code != 0 {
            let category = outcome
                .data
                .as_ref()
                .and_then(|data| data.get(DATA_ERROR_CATEGORY_KEY))
                .and_then(Value::as_str)
                .unwrap_or("internal")
                .to_owned();
            let message = outcome
                .data
                .as_ref()
                .and_then(|data| data.get(DATA_ERROR_MESSAGE_KEY))
                .and_then(Value::as_str)
                .unwrap_or(&outcome.summary)
                .to_owned();
            envelope.errors = vec![CliError {
                category,
                exit_code,
                message,
                file: None,
                cause: None,
                next_step: None,
            }];
        }
        envelope
    }

    /// Failure envelope for a runtime error.
    #[must_use]
    pub fn error(command: Option<String>, err: &MpdfuError) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ok: false,
            command,
            exit_code: err.exit_code(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            warnings: Vec::new(),
            errors: vec![CliError::from_error(err)],
            result: Value::Null,
        }
    }

    /// Serialise as pretty JSON text (one object, trailing newline
    /// added by the caller-facing renderer in `run`).
    ///
    /// # Errors
    /// Internal error when serialisation unexpectedly fails.
    pub fn to_json_string(&self) -> mpdfu_runtime::Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|err| MpdfuError::internal(format!("could not serialise JSON result: {err}")))
    }
}

fn path_strings(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{CliError, EXIT_CODES, JsonEnvelope, SCHEMA_VERSION, exit_code_for_error};
    use mpdfu_runtime::MpdfuError;
    use std::path::PathBuf;

    #[test]
    fn error_mapping_covers_every_exit_code() {
        let samples: Vec<(MpdfuError, u8, &str)> = vec![
            (
                MpdfuError::verification_negative("signature invalid"),
                1,
                "verification-negative",
            ),
            (MpdfuError::usage("bad flag"), 2, "usage"),
            (
                MpdfuError::input_unavailable("/in/a.pdf", "not found"),
                3,
                "input-unavailable",
            ),
            (
                MpdfuError::password_required(Some(PathBuf::from("/in/a.pdf"))),
                4,
                "password",
            ),
            (MpdfuError::unsupported("bad xref"), 5, "unsupported-input"),
            (
                MpdfuError::output_collision("/out/a.pdf"),
                6,
                "output-collision",
            ),
            (
                MpdfuError::batch_partial_failure(1, 3),
                7,
                "batch-partial-failure",
            ),
            (MpdfuError::cancelled("merge"), 8, "cancelled"),
            (MpdfuError::internal("boom"), 9, "internal"),
            (
                MpdfuError::NotImplemented {
                    feature: "stub".to_owned(),
                },
                9,
                "internal",
            ),
            (MpdfuError::Io(std::io::Error::other("disk")), 9, "internal"),
        ];
        for (err, code, category) in &samples {
            assert_eq!(exit_code_for_error(err), *code, "error: {err}");
            let structured = CliError::from_error(err);
            assert_eq!(structured.exit_code, *code);
            assert_eq!(structured.category, *category);
        }
        // The documented table lists every code 0-9 exactly once.
        let codes: Vec<u8> = EXIT_CODES.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn structured_fields_name_file_cause_and_next_step() {
        let err = MpdfuError::input_unavailable("/docs/a.pdf", "permission denied");
        let structured = CliError::from_error(&err);
        assert_eq!(structured.file.as_deref(), Some("/docs/a.pdf"));
        assert_eq!(structured.cause.as_deref(), Some("permission denied"));
        assert!(
            structured
                .next_step
                .as_deref()
                .unwrap_or("")
                .contains("check")
        );

        let err = MpdfuError::output_collision("/out/a-merge.pdf");
        let structured = CliError::from_error(&err);
        assert_eq!(structured.file.as_deref(), Some("/out/a-merge.pdf"));
        assert!(structured.message.contains("already exists"));

        let err = MpdfuError::password_incorrect(Some(PathBuf::from("/in/a.pdf")));
        let structured = CliError::from_error(&err);
        assert_eq!(structured.file.as_deref(), Some("/in/a.pdf"));
        assert_eq!(structured.category, "password");
    }

    #[test]
    fn envelopes_serialise_with_the_documented_shape() {
        let outcome = mpdfu_runtime::CommandOutcome::new("ok")
            .inputs(vec![PathBuf::from("/in/a.pdf")])
            .outputs(vec![PathBuf::from("/out/a.pdf")])
            .warning("heads up")
            .data(serde_json::json!({"pages": 2}));
        let envelope = JsonEnvelope::success("inspect", &outcome);
        assert!(envelope.ok);
        assert_eq!(envelope.exit_code, 0);
        assert_eq!(envelope.schema_version, SCHEMA_VERSION);
        let text = envelope.to_json_string().unwrap_or_default();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["ok"], true);
        assert_eq!(value["command"], "inspect");
        assert_eq!(value["result"]["pages"], 2);
        assert_eq!(value["errors"], serde_json::json!([]));

        let failure = JsonEnvelope::error(Some("inspect".to_owned()), &MpdfuError::usage("nope"));
        assert!(!failure.ok);
        assert_eq!(failure.exit_code, 2);
        assert_eq!(failure.result, serde_json::Value::Null);
        assert_eq!(failure.errors.len(), 1);
    }
}
