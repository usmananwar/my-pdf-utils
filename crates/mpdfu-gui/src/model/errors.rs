//! Mapping from runtime [`MpdfuError`] values to presentation-ready reports.
//!
//! The runtime error taxonomy is the single source of truth for categories and
//! exit codes. This module adds what a dialog needs: a short plain-language
//! title per category (from the string bundle), the operation that failed, the
//! affected file, the cause, a next action, and a copyable technical section.
//! Raw stack traces and bare engine codes are never shown; the technical
//! section lists the machine-readable category and exit code next to the
//! human-readable message.

use std::path::PathBuf;

use mpdfu_runtime::MpdfuError;
use mpdfu_runtime::error::ErrorCategory;

use crate::i18n::{TextId, t};

/// Presentation-ready description of one error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorReport {
    /// Stable runtime category.
    pub category: ErrorCategory,
    /// Short title identifier for the category.
    pub title: TextId,
    /// What the application was trying to do.
    pub operation: String,
    /// File involved, when the error carries one.
    pub file: Option<PathBuf>,
    /// Plain-language cause.
    pub cause: String,
    /// Suggested next action.
    pub next_action: String,
    /// Copyable technical detail (category, exit code, full message).
    pub technical: String,
}

impl ErrorReport {
    /// Build a report for `error` while performing `operation`.
    #[must_use]
    pub fn from_error(error: &MpdfuError, operation: impl Into<String>) -> Self {
        let category = error.category();
        let (cause, next_action) = split_cause_and_action(error);
        let operation = operation.into();
        let display = error.to_string();
        // i18n-exempt: machine-readable technical detail, deliberately not localized.
        let technical = format!(
            "my-pdf-utils {}\ncategory: {}\nexit code: {}\noperation: {}\n{}",
            env!("CARGO_PKG_VERSION"),
            category.as_str(),
            category.exit_code(),
            operation,
            display
        );
        Self {
            category,
            title: category_title(category),
            operation,
            file: error_file(error),
            cause,
            next_action,
            technical,
        }
    }

    /// Short one-line summary: title and cause.
    #[must_use]
    pub fn headline(&self) -> String {
        format!("{}: {}", t(self.title), self.cause)
    }
}

/// Title identifier for a category.
///
/// The match is exhaustive on purpose: a new runtime category must decide its
/// title here instead of silently showing an empty dialog.
#[must_use]
pub fn category_title(category: ErrorCategory) -> TextId {
    match category {
        ErrorCategory::VerificationNegative => TextId::ERROR_CATEGORY_VERIFICATION_NEGATIVE,
        ErrorCategory::Usage => TextId::ERROR_CATEGORY_USAGE,
        ErrorCategory::InputUnavailable => TextId::ERROR_CATEGORY_INPUT_UNAVAILABLE,
        ErrorCategory::Password => TextId::ERROR_CATEGORY_PASSWORD,
        ErrorCategory::UnsupportedInput => TextId::ERROR_CATEGORY_UNSUPPORTED_INPUT,
        ErrorCategory::OutputCollision => TextId::ERROR_CATEGORY_OUTPUT_COLLISION,
        ErrorCategory::BatchPartialFailure => TextId::ERROR_CATEGORY_BATCH_PARTIAL_FAILURE,
        ErrorCategory::Cancelled => TextId::ERROR_CATEGORY_CANCELLED,
        ErrorCategory::Internal => TextId::ERROR_CATEGORY_INTERNAL,
    }
}

/// Fallback next action identifier for a category.
#[must_use]
pub fn category_action(category: ErrorCategory) -> TextId {
    match category {
        ErrorCategory::VerificationNegative => TextId::ERROR_NEXT_VERIFICATION_NEGATIVE,
        ErrorCategory::Usage => TextId::ERROR_NEXT_USAGE,
        ErrorCategory::InputUnavailable => TextId::ERROR_NEXT_INPUT_UNAVAILABLE,
        ErrorCategory::Password => TextId::ERROR_NEXT_PASSWORD,
        ErrorCategory::UnsupportedInput => TextId::ERROR_NEXT_UNSUPPORTED_INPUT,
        ErrorCategory::OutputCollision => TextId::ERROR_NEXT_OUTPUT_COLLISION,
        ErrorCategory::BatchPartialFailure => TextId::ERROR_NEXT_BATCH_PARTIAL_FAILURE,
        ErrorCategory::Cancelled => TextId::ERROR_NEXT_CANCELLED,
        ErrorCategory::Internal => TextId::ERROR_NEXT_INTERNAL,
    }
}

/// The specific action carried by the error variant, if any.
fn carried_action(error: &MpdfuError) -> Option<&str> {
    match error {
        MpdfuError::VerificationNegative { action, .. }
        | MpdfuError::InputUnavailable { action, .. }
        | MpdfuError::Unsupported { action, .. }
        | MpdfuError::BatchPartialFailure { action, .. }
        | MpdfuError::Cancelled { action, .. }
        | MpdfuError::Internal { action, .. } => Some(action),
        MpdfuError::OutputCollision { remedy, .. } => Some(remedy),
        MpdfuError::NotImplemented { .. }
        | MpdfuError::InvalidInput { .. }
        | MpdfuError::Io(_)
        | MpdfuError::Password { .. } => None,
    }
}

/// Split the runtime message into cause and next action.
///
/// The runtime renders variants that carry an action as
/// `"<cause>. Next: <action>"`; stripping that exact suffix keeps cause and
/// action separate without duplicating the taxonomy here. If the format ever
/// changes, the whole message becomes the cause and the category fallback is
/// used for the action.
fn split_cause_and_action(error: &MpdfuError) -> (String, String) {
    let display = error.to_string();
    if let Some(action) = carried_action(error) {
        // i18n-exempt: protocol marker of the runtime's English rendering.
        let suffix = format!(". Next: {action}");
        if let Some(cause) = display.strip_suffix(&suffix) {
            return (cause.to_owned(), action.to_owned());
        }
    }
    // Variants without a structured action still render "Next: …" in their
    // message (for example password errors), so split on the last marker.
    // i18n-exempt: protocol marker, not UI copy.
    if let Some((cause, action)) = display.rsplit_once(". Next: ") {
        return (cause.to_owned(), action.to_owned());
    }
    (display, t(category_action(error.category())).to_owned())
}

/// File carried by the error variant, if any.
fn error_file(error: &MpdfuError) -> Option<PathBuf> {
    match error {
        MpdfuError::InputUnavailable { path, .. } => Some(path.clone()),
        MpdfuError::Password { path, .. } => path.clone(),
        MpdfuError::OutputCollision { candidate, .. } => Some(candidate.clone()),
        MpdfuError::NotImplemented { .. }
        | MpdfuError::InvalidInput { .. }
        | MpdfuError::Io(_)
        | MpdfuError::VerificationNegative { .. }
        | MpdfuError::Unsupported { .. }
        | MpdfuError::BatchPartialFailure { .. }
        | MpdfuError::Cancelled { .. }
        | MpdfuError::Internal { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorReport, category_action, category_title};
    use crate::i18n::Bundle;
    use mpdfu_runtime::MpdfuError;
    use mpdfu_runtime::error::ErrorCategory;
    use std::path::PathBuf;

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

    fn sample_errors() -> Vec<MpdfuError> {
        vec![
            mpdfu_runtime::not_implemented("stub feature"),
            MpdfuError::usage("bad option"),
            MpdfuError::input_unavailable("/in/doc.pdf", "permission denied"),
            MpdfuError::password_incorrect(Some(PathBuf::from("/keys/doc.key"))),
            MpdfuError::unsupported("unknown encoding"),
            MpdfuError::output_collision("/out/merged.pdf"),
            MpdfuError::batch_partial_failure(2, 5),
            MpdfuError::cancelled("split"),
            MpdfuError::internal("index out of range"),
            MpdfuError::verification_negative("no pages matched the filter"),
        ]
    }

    #[test]
    fn every_category_has_a_title_and_action_in_the_bundle() {
        let bundle = Bundle::english();
        for category in ALL_CATEGORIES {
            assert!(bundle.contains(category_title(*category)), "{category:?}");
            assert!(bundle.contains(category_action(*category)), "{category:?}");
        }
    }

    #[test]
    fn every_runtime_category_is_exercised() {
        let mut seen: Vec<ErrorCategory> = Vec::new();
        for error in sample_errors() {
            let report = ErrorReport::from_error(&error, "unit test");
            if !seen.contains(&report.category) {
                seen.push(report.category);
            }
        }
        for category in ALL_CATEGORIES {
            assert!(seen.contains(category), "missing sample for {category:?}");
        }
    }

    #[test]
    fn reports_are_plain_language_and_complete() {
        for error in sample_errors() {
            let report = ErrorReport::from_error(&error, "opening a document");
            assert!(!report.operation.is_empty());
            assert!(!report.cause.trim().is_empty(), "{error}");
            assert!(!report.next_action.trim().is_empty(), "{error}");
            assert!(!report.headline().trim().is_empty());
            assert!(
                !report.cause.contains("Next:"),
                "cause must not repeat the action: {}",
                report.cause
            );
            // Technical detail is copyable and machine-readable, never a
            // stack trace.
            assert!(report.technical.contains(report.category.as_str()));
            assert!(
                report
                    .technical
                    .contains(&report.category.exit_code().to_string())
            );
            assert!(!report.technical.contains("panicked at"));
            assert!(!report.technical.contains("RUST_BACKTRACE"));
            assert!(!report.technical.contains("stack backtrace"));
        }
    }

    #[test]
    fn files_are_extracted_from_path_carrying_variants() {
        let cases = [
            (
                MpdfuError::input_unavailable("/in/a.pdf", "gone"),
                Some(PathBuf::from("/in/a.pdf")),
            ),
            (
                MpdfuError::password_required(Some(PathBuf::from("/keys/a.key"))),
                Some(PathBuf::from("/keys/a.key")),
            ),
            (
                MpdfuError::output_collision("/out/a.pdf"),
                Some(PathBuf::from("/out/a.pdf")),
            ),
            (MpdfuError::internal("boom"), None),
            (MpdfuError::cancelled("merge"), None),
        ];
        for (error, expected) in cases {
            let report = ErrorReport::from_error(&error, "test");
            assert_eq!(report.file, expected, "{error}");
        }
    }

    #[test]
    fn carried_action_is_used_verbatim() {
        let error = MpdfuError::input_unavailable("/in/a.pdf", "gone");
        let report = ErrorReport::from_error(&error, "test");
        assert!(report.next_action.contains("check that the path exists"));
        assert!(report.cause.contains("/in/a.pdf"));
        assert!(report.cause.contains("gone"));

        // Variants without an action get the category fallback.
        let report = ErrorReport::from_error(&MpdfuError::usage("bad flag"), "test");
        assert_eq!(
            report.next_action,
            crate::i18n::t(category_action(ErrorCategory::Usage))
        );
    }
}
