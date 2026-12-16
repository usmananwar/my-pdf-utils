//! Error taxonomy, exit codes, and the shared error type.
//!
//! Every failure surfaced by the workspace maps to one stable
//! [`ErrorCategory`], and each category has a documented process exit code
//! via [`ErrorCategory::exit_code`]. Success is exit code `0` and is never
//! produced by an error value.
//!
//! Errors carry structured context (file/path, cause, next action) and
//! render plain-language [`Display`](fmt::Display) messages. The messages
//! and the derived `Debug` output never include secrets: password errors
//! hold only a reason and an optional file path, never the passphrase
//! itself, and callers must not place key material or document text into
//! the free-form `detail`/`message` fields.

use std::fmt;
use std::path::PathBuf;

/// Stable category every [`MpdfuError`] maps to.
///
/// The exit code is the contract used by the CLI and GUI frontends; it is
/// stable across releases and must not be renumbered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    /// The operation completed and verified a negative result (exit `1`).
    VerificationNegative,
    /// Invalid input or misuse of the tool (exit `2`).
    Usage,
    /// A required input file is missing or unreadable (exit `3`).
    InputUnavailable,
    /// A password is required or was incorrect (exit `4`).
    Password,
    /// The input is unsupported or corrupt (exit `5`).
    UnsupportedInput,
    /// The requested output path already exists (exit `6`).
    OutputCollision,
    /// A batch finished but some of its items failed (exit `7`).
    BatchPartialFailure,
    /// The operation was cancelled before completion (exit `8`).
    Cancelled,
    /// Unexpected internal failure (exit `9`).
    Internal,
}

impl ErrorCategory {
    /// Process exit code for this category.
    ///
    /// `0` is reserved for success and is never returned by an error.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::VerificationNegative => 1,
            Self::Usage => 2,
            Self::InputUnavailable => 3,
            Self::Password => 4,
            Self::UnsupportedInput => 5,
            Self::OutputCollision => 6,
            Self::BatchPartialFailure => 7,
            Self::Cancelled => 8,
            Self::Internal => 9,
        }
    }

    /// Stable machine-readable name for logs and reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerificationNegative => "verification-negative",
            Self::Usage => "usage",
            Self::InputUnavailable => "input-unavailable",
            Self::Password => "password",
            Self::UnsupportedInput => "unsupported-input",
            Self::OutputCollision => "output-collision",
            Self::BatchPartialFailure => "batch-partial-failure",
            Self::Cancelled => "cancelled",
            Self::Internal => "internal",
        }
    }
}

/// Why a password check failed.
///
/// Carries no secret material: never store the submitted passphrase here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PasswordReason {
    /// No password was supplied where one is needed.
    Required,
    /// A supplied password did not match.
    Incorrect,
}

impl PasswordReason {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Incorrect => "incorrect",
        }
    }
}

/// Error type used across the workspace.
///
/// The first three variants are part of the long-standing public surface;
/// the remaining variants implement the issue-#3 taxonomy. Every variant
/// maps to a documented [`ErrorCategory`] and exit code.
#[derive(Debug)]
pub enum MpdfuError {
    /// An operation was called before its feature is implemented.
    ///
    /// Maps to [`ErrorCategory::Internal`] (exit `9`): an unimplemented
    /// code path is a defect in this build, not a user mistake.
    NotImplemented {
        /// Short name of the unimplemented feature or operation.
        feature: String,
    },
    /// Caller supplied input that failed validation.
    ///
    /// Maps to [`ErrorCategory::Usage`] (exit `2`).
    InvalidInput {
        /// Human-readable explanation of the validation failure.
        message: String,
    },
    /// An underlying I/O operation failed.
    ///
    /// Maps to [`ErrorCategory::Internal`] (exit `9`). I/O failures on
    /// *input* files should be reported through
    /// [`MpdfuError::input_unavailable`] so they map to exit `3` instead;
    /// a bare [`std::io::Error`] carries no path context to classify with.
    Io(std::io::Error),
    /// The operation completed and verified a negative result (exit `1`).
    VerificationNegative {
        /// What the check found.
        message: String,
        /// Suggested next action for the user.
        action: String,
    },
    /// A required input file is missing or unreadable (exit `3`).
    InputUnavailable {
        /// Path of the input that could not be read.
        path: PathBuf,
        /// Underlying cause, in plain language.
        cause: String,
        /// Suggested next action for the user.
        action: String,
    },
    /// A password is required or was incorrect (exit `4`).
    ///
    /// This variant never stores the passphrase — only whether it was
    /// missing or wrong — so `Display`/`Debug` cannot leak it.
    Password {
        /// Whether the password was missing or simply wrong.
        reason: PasswordReason,
        /// Path of the protected file, when known.
        path: Option<PathBuf>,
    },
    /// The input is unsupported or corrupt (exit `5`).
    Unsupported {
        /// Plain-language description of what is wrong.
        detail: String,
        /// Suggested next action for the user.
        action: String,
    },
    /// The output path already exists (exit `6`).
    OutputCollision {
        /// The candidate output path that was refused.
        candidate: PathBuf,
        /// How to resolve the collision (rename, move, or enable overwrite).
        remedy: String,
    },
    /// A batch finished but some items failed (exit `7`).
    BatchPartialFailure {
        /// Number of items that failed.
        failed: usize,
        /// Total number of items in the batch.
        total: usize,
        /// Suggested next action for the user.
        action: String,
    },
    /// The operation was cancelled before completion (exit `8`).
    Cancelled {
        /// Name of the operation that was cancelled.
        operation: String,
        /// Suggested next action for the user.
        action: String,
    },
    /// Unexpected internal failure (exit `9`).
    Internal {
        /// Plain-language description of what failed.
        detail: String,
        /// Suggested next action for the user.
        action: String,
    },
}

impl MpdfuError {
    /// The completed check reported a negative result (exit `1`).
    #[must_use]
    pub fn verification_negative(message: impl Into<String>) -> Self {
        Self::VerificationNegative {
            message: message.into(),
            action: "no action needed; the check finished and reported a negative result"
                .to_owned(),
        }
    }

    /// An input file is missing or unreadable (exit `3`).
    #[must_use]
    pub fn input_unavailable(path: impl Into<PathBuf>, cause: impl Into<String>) -> Self {
        Self::InputUnavailable {
            path: path.into(),
            cause: cause.into(),
            action: "check that the path exists and that you can read it, then try again"
                .to_owned(),
        }
    }

    /// Classify an I/O failure on an input file (exit `3`).
    #[must_use]
    pub fn input_io(path: impl Into<PathBuf>, err: &std::io::Error) -> Self {
        Self::input_unavailable(path, err.to_string())
    }

    /// A password is needed but none was supplied (exit `4`).
    #[must_use]
    pub fn password_required(path: Option<PathBuf>) -> Self {
        Self::Password {
            reason: PasswordReason::Required,
            path,
        }
    }

    /// The supplied password did not match (exit `4`).
    #[must_use]
    pub fn password_incorrect(path: Option<PathBuf>) -> Self {
        Self::Password {
            reason: PasswordReason::Incorrect,
            path,
        }
    }

    /// The input is unsupported or corrupt (exit `5`).
    #[must_use]
    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::Unsupported {
            detail: detail.into(),
            action: "verify the file opens correctly and is in a supported format, then try again"
                .to_owned(),
        }
    }

    /// The output path already exists (exit `6`).
    ///
    /// The default remedy matches the deterministic naming policy: pick
    /// another name, move the existing file, or enable overwrite.
    #[must_use]
    pub fn output_collision(candidate: impl Into<PathBuf>) -> Self {
        Self::output_collision_with_remedy(
            candidate,
            "choose a different output name, move the existing file, or enable overwrite",
        )
    }

    /// The output path already exists, with a custom remedy (exit `6`).
    #[must_use]
    pub fn output_collision_with_remedy(
        candidate: impl Into<PathBuf>,
        remedy: impl Into<String>,
    ) -> Self {
        Self::OutputCollision {
            candidate: candidate.into(),
            remedy: remedy.into(),
        }
    }

    /// A batch finished with failed items (exit `7`).
    #[must_use]
    pub fn batch_partial_failure(failed: usize, total: usize) -> Self {
        Self::BatchPartialFailure {
            failed,
            total,
            action: "review the failed items reported above and run them again".to_owned(),
        }
    }

    /// The operation was cancelled (exit `8`).
    #[must_use]
    pub fn cancelled(operation: impl Into<String>) -> Self {
        Self::Cancelled {
            operation: operation.into(),
            action: "start the operation again when you are ready".to_owned(),
        }
    }

    /// Unexpected internal failure (exit `9`).
    #[must_use]
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::Internal {
            detail: detail.into(),
            action: "retry the operation; if it keeps failing, report the detail above".to_owned(),
        }
    }

    /// Invalid input or misuse of the tool (exit `2`).
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
        }
    }

    /// The stable category this error belongs to.
    #[must_use]
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::NotImplemented { .. } | Self::Io(_) | Self::Internal { .. } => {
                ErrorCategory::Internal
            }
            Self::InvalidInput { .. } => ErrorCategory::Usage,
            Self::VerificationNegative { .. } => ErrorCategory::VerificationNegative,
            Self::InputUnavailable { .. } => ErrorCategory::InputUnavailable,
            Self::Password { .. } => ErrorCategory::Password,
            Self::Unsupported { .. } => ErrorCategory::UnsupportedInput,
            Self::OutputCollision { .. } => ErrorCategory::OutputCollision,
            Self::BatchPartialFailure { .. } => ErrorCategory::BatchPartialFailure,
            Self::Cancelled { .. } => ErrorCategory::Cancelled,
        }
    }

    /// Process exit code for this error (see [`ErrorCategory::exit_code`]).
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        self.category().exit_code()
    }
}

impl fmt::Display for MpdfuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented { feature } => {
                write!(f, "not implemented yet: {feature}")
            }
            Self::InvalidInput { message } => write!(f, "invalid input: {message}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::VerificationNegative { message, action } => {
                write!(f, "{message}. Next: {action}")
            }
            Self::InputUnavailable {
                path,
                cause,
                action,
            } => write!(
                f,
                "cannot read input file '{}': {cause}. Next: {action}",
                path.display()
            ),
            Self::Password { reason, path } => {
                let subject = match path {
                    Some(path) => format!(" for '{}'", path.display()),
                    None => String::new(),
                };
                match reason {
                    PasswordReason::Required => write!(
                        f,
                        "a password is required{subject}. Next: provide the password and try again"
                    ),
                    PasswordReason::Incorrect => write!(
                        f,
                        "the password{subject} is not correct. Next: check the password and try again"
                    ),
                }
            }
            Self::Unsupported { detail, action } => write!(f, "{detail}. Next: {action}"),
            Self::OutputCollision { candidate, remedy } => write!(
                f,
                "output file '{}' already exists. Next: {remedy}",
                candidate.display()
            ),
            Self::BatchPartialFailure {
                failed,
                total,
                action,
            } => write!(
                f,
                "finished, but {failed} of {total} items failed. Next: {action}"
            ),
            Self::Cancelled { operation, action } => {
                write!(f, "operation '{operation}' was cancelled. Next: {action}")
            }
            Self::Internal { detail, action } => {
                write!(f, "internal error: {detail}. Next: {action}")
            }
        }
    }
}

impl std::error::Error for MpdfuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::NotImplemented { .. }
            | Self::InvalidInput { .. }
            | Self::VerificationNegative { .. }
            | Self::InputUnavailable { .. }
            | Self::Password { .. }
            | Self::Unsupported { .. }
            | Self::OutputCollision { .. }
            | Self::BatchPartialFailure { .. }
            | Self::Cancelled { .. }
            | Self::Internal { .. } => None,
        }
    }
}

impl From<std::io::Error> for MpdfuError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Convenience constructor for the "not implemented" stub error.
#[must_use]
pub fn not_implemented(feature: &str) -> MpdfuError {
    MpdfuError::NotImplemented {
        feature: feature.to_owned(),
    }
}

/// Result type alias used across the workspace.
pub type Result<T> = std::result::Result<T, MpdfuError>;

#[cfg(test)]
mod tests {
    use super::{ErrorCategory, MpdfuError, PasswordReason, not_implemented};
    use std::path::PathBuf;

    #[test]
    fn not_implemented_displays_feature_name() {
        let err = not_implemented("example feature");
        assert_eq!(err.to_string(), "not implemented yet: example feature");
        assert!(matches!(err, MpdfuError::NotImplemented { .. }));
    }

    #[test]
    fn io_error_converts_and_displays() {
        let err: MpdfuError = std::io::Error::from_raw_os_error(2).into();
        assert!(err.to_string().starts_with("I/O error:"));
    }

    /// Table-driven: one representative error per variant -> exit code.
    #[test]
    fn every_category_maps_to_its_exit_code() {
        let samples: Vec<(MpdfuError, u8)> = vec![
            (not_implemented("stub"), 9),
            (
                MpdfuError::InvalidInput {
                    message: "bad flag".to_owned(),
                },
                2,
            ),
            (MpdfuError::Io(std::io::Error::other("disk")), 9),
            (MpdfuError::verification_negative("no pages matched"), 1),
            (
                MpdfuError::input_unavailable("/in/doc.pdf", "file not found"),
                3,
            ),
            (MpdfuError::password_required(None), 4),
            (
                MpdfuError::password_incorrect(Some(PathBuf::from("/k/vault"))),
                4,
            ),
            (MpdfuError::unsupported("unknown encoding"), 5),
            (MpdfuError::output_collision("/out/doc-merge.pdf"), 6),
            (MpdfuError::batch_partial_failure(2, 5), 7),
            (MpdfuError::cancelled("split"), 8),
            (MpdfuError::internal("index out of range"), 9),
        ];

        // Every category must be exercised by the table.
        let mut covered = vec![false; ALL_CATEGORIES.len()];
        for (err, expected) in &samples {
            assert_eq!(err.exit_code(), *expected, "error: {err}");
            assert_eq!(err.category().exit_code(), *expected);
            if let Some(position) = ALL_CATEGORIES
                .iter()
                .position(|category| *category == err.category())
            {
                covered[position] = true;
            }
        }
        assert!(
            covered.iter().all(|seen| *seen),
            "categories missing from the table"
        );

        // Success is never produced by an error.
        for (err, _) in &samples {
            assert_ne!(err.exit_code(), 0);
        }
    }

    /// Every category has a stable machine-readable name.
    #[test]
    fn category_names_are_stable() {
        assert_eq!(
            ErrorCategory::VerificationNegative.as_str(),
            "verification-negative"
        );
        assert_eq!(ErrorCategory::Usage.as_str(), "usage");
        assert_eq!(
            ErrorCategory::InputUnavailable.as_str(),
            "input-unavailable"
        );
        assert_eq!(ErrorCategory::Password.as_str(), "password");
        assert_eq!(
            ErrorCategory::UnsupportedInput.as_str(),
            "unsupported-input"
        );
        assert_eq!(ErrorCategory::OutputCollision.as_str(), "output-collision");
        assert_eq!(
            ErrorCategory::BatchPartialFailure.as_str(),
            "batch-partial-failure"
        );
        assert_eq!(ErrorCategory::Cancelled.as_str(), "cancelled");
        assert_eq!(ErrorCategory::Internal.as_str(), "internal");
        assert_eq!(PasswordReason::Required.as_str(), "required");
        assert_eq!(PasswordReason::Incorrect.as_str(), "incorrect");
    }

    /// Plain-language messages carry file, cause, and next action.
    #[test]
    fn display_is_plain_language_with_next_action() {
        let err = MpdfuError::input_unavailable("/docs/report.pdf", "permission denied");
        let text = err.to_string();
        assert!(text.contains("/docs/report.pdf"));
        assert!(text.contains("permission denied"));
        assert!(text.contains("Next:"));

        let err = MpdfuError::output_collision("/out/report-merge.pdf");
        let text = err.to_string();
        assert!(text.contains("/out/report-merge.pdf"));
        assert!(text.contains("already exists"));
        assert!(text.contains("Next:"));

        let err = MpdfuError::password_incorrect(Some(PathBuf::from("/keys/doc.key")));
        let text = err.to_string();
        assert!(text.contains("not correct"));
        assert!(text.contains("/keys/doc.key"));
        assert!(text.contains("Next:"));
    }

    /// No secret material can appear in `Display`/`Debug`: password errors
    /// store no passphrase and no constructor accepts one. Free-form
    /// `detail`/`message` fields are documented as plain-language,
    /// secret-free caller text, so they are exercised with benign values.
    #[test]
    fn no_secret_leakage_in_display_or_debug() {
        const PASSPHRASE: &str = "hunter2-sentinel-passphrase";

        let errors = vec![
            MpdfuError::password_required(Some(PathBuf::from("/vault/secret.key"))),
            MpdfuError::password_incorrect(Some(PathBuf::from("/vault/secret.key"))),
            MpdfuError::password_incorrect(None),
            MpdfuError::internal("write lock unavailable"),
            MpdfuError::unsupported("container version 9"),
            MpdfuError::output_collision("/out/report-merge.pdf"),
        ];
        for err in errors {
            let rendered = format!("{err} {err:?}");
            assert!(
                !rendered.contains(PASSPHRASE),
                "passphrase leaked: {rendered}"
            );
            assert!(
                !rendered.contains("-----BEGIN"),
                "raw key marker leaked: {rendered}"
            );
        }

        // The password variant is structurally secret-free: it renders only
        // the reason and the file path, never a submitted password.
        let err = MpdfuError::password_incorrect(None);
        assert!(err.to_string().contains("password"));
        assert!(!err.to_string().contains(PASSPHRASE));
    }

    /// The full list of categories, used by the coverage check above.
    const ALL_CATEGORIES: &[ErrorCategory] = &[
        ErrorCategory::VerificationNegative,
        ErrorCategory::Usage,
        ErrorCategory::InputUnavailable,
        ErrorCategory::Password,
        ErrorCategory::UnsupportedInput,
        ErrorCategory::OutputCollision,
        ErrorCategory::BatchPartialFailure,
        ErrorCategory::Cancelled,
        ErrorCategory::Internal,
    ];
}
