//! Application configuration API (stub).

use std::path::PathBuf;

use crate::{Result, not_implemented};

/// Runtime configuration. Fields are added by later work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// Optional directory override resolved from the environment or flags.
    pub data_dir: Option<PathBuf>,
}

impl Config {
    /// Build a configuration from defaults only (no file or environment I/O).
    #[must_use]
    pub fn defaults() -> Self {
        Self::default()
    }

    /// Load configuration from disk/environment. Stub: not implemented yet.
    ///
    /// # Errors
    /// Always returns a "not implemented" error while this is a stub.
    pub fn load() -> Result<Self> {
        Err(not_implemented("config load"))
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn defaults_are_empty() {
        assert_eq!(Config::defaults(), Config::default());
    }
}
