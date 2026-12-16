//! Atomic file replacement API (stub).
//!
//! Real crash-safe replacement (write to a temporary file in the target
//! directory, flush, then rename over the destination) is implemented in
//! later work. Until then every function returns a typed
//! [`crate::MpdfuError::NotImplemented`] error instead of touching data.

use std::path::Path;

use crate::{Result, not_implemented};

/// Replace the contents of `path` atomically. Stub: not implemented yet.
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn write_atomic(_path: &Path, _bytes: &[u8]) -> Result<()> {
    Err(not_implemented("atomic file write"))
}

/// Replace `target` with the already-written temporary file `temp`.
/// Stub: not implemented yet.
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn replace_atomic(_temp: &Path, _target: &Path) -> Result<()> {
    Err(not_implemented("atomic file replacement"))
}
