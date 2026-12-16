//! Shared error type for the workspace.
//!
//! Stub operations return [`MpdfuError::NotImplemented`] so that frontends
//! can present a clear message instead of crashing when a feature has not
//! been implemented yet.

use std::fmt;

/// Error type used across the workspace.
#[derive(Debug)]
pub enum MpdfuError {
    /// An operation was called before its feature is implemented.
    NotImplemented {
        /// Short name of the unimplemented feature or operation.
        feature: String,
    },
    /// Caller supplied input that failed validation.
    InvalidInput {
        /// Human-readable explanation of the validation failure.
        message: String,
    },
    /// An underlying I/O operation failed.
    Io(std::io::Error),
}

impl fmt::Display for MpdfuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented { feature } => {
                write!(f, "not implemented yet: {feature}")
            }
            Self::InvalidInput { message } => write!(f, "invalid input: {message}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for MpdfuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::NotImplemented { .. } | Self::InvalidInput { .. } => None,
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
    use super::{MpdfuError, not_implemented};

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
}
