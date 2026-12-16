//! Logging API (stub).
//!
//! Later work wires this to a real logger. For now initialisation returns a
//! typed "not implemented" error so callers cannot silently depend on log
//! output existing.

use crate::{Result, not_implemented};

/// Initialise logging. Stub: not implemented yet.
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn init() -> Result<()> {
    Err(not_implemented("logging init"))
}
