//! Shared document engine (stub).
//!
//! Every feature domain talks to documents through this crate, and this
//! crate talks to the runtime/safety layer. No PDF parsing or rendering is
//! implemented yet: operations return a typed "not implemented" error from
//! `mpdfu-runtime` instead of panicking or silently doing nothing.

use std::path::Path;

use mpdfu_runtime::{Result, not_implemented};

/// Stable identifier reported by the engine stub.
pub const ENGINE_NAME: &str = "mpdfu-engine";

/// Summary information about a document. Populated by later work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentInfo {
    /// Number of pages in the document.
    pub page_count: u32,
}

/// Handle to the shared document engine. Stub implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct PdfEngine;

impl PdfEngine {
    /// Create a new engine handle. The stub keeps no state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Inspect a document at `path`. Stub: not implemented yet.
    ///
    /// # Errors
    /// Always returns a "not implemented" error while this is a stub.
    pub fn inspect_document(&self, _path: &Path) -> Result<DocumentInfo> {
        Err(not_implemented("engine document inspection"))
    }
}

#[cfg(test)]
mod tests {
    use super::{ENGINE_NAME, PdfEngine};
    use std::path::Path;

    #[test]
    fn engine_stub_reports_not_implemented() {
        let engine = PdfEngine::new();
        let result = engine.inspect_document(Path::new("example.pdf"));
        assert!(result.is_err());
        assert_eq!(ENGINE_NAME, "mpdfu-engine");
    }
}
