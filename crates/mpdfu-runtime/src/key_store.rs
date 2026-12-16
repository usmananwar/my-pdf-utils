//! Key-store API (stub).
//!
//! The trait fixes the shape later implementations must provide (secret
//! storage for keys used by security/signing features). The stub
//! implementation below returns "not implemented" errors and never stores
//! anything.

use crate::{Result, not_implemented};

/// Minimal secret storage interface.
pub trait KeyStore {
    /// Fetch the secret stored under `id`, if any.
    ///
    /// # Errors
    /// Implementations return an error when storage is unavailable or the
    /// backend fails.
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>>;

    /// Store `secret` under `id`, replacing any previous value.
    ///
    /// # Errors
    /// Implementations return an error when storage is unavailable or the
    /// backend fails.
    fn put(&self, id: &str, secret: &[u8]) -> Result<()>;

    /// Remove the secret stored under `id`, if present.
    ///
    /// # Errors
    /// Implementations return an error when storage is unavailable or the
    /// backend fails.
    fn delete(&self, id: &str) -> Result<()>;
}

/// Key store that refuses every operation until a real backend lands.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableKeyStore;

impl KeyStore for UnavailableKeyStore {
    fn get(&self, _id: &str) -> Result<Option<Vec<u8>>> {
        Err(not_implemented("key store get"))
    }

    fn put(&self, _id: &str, _secret: &[u8]) -> Result<()> {
        Err(not_implemented("key store put"))
    }

    fn delete(&self, _id: &str) -> Result<()> {
        Err(not_implemented("key store delete"))
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyStore, UnavailableKeyStore};

    #[test]
    fn unavailable_store_reports_not_implemented() {
        let store = UnavailableKeyStore;
        assert!(store.get("x").is_err());
        assert!(store.put("x", b"secret").is_err());
        assert!(store.delete("x").is_err());
    }
}
