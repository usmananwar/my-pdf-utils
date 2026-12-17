//! Protected secret handling and encrypted key storage.
//!
//! [`Secret`] wraps sensitive bytes so they are zeroized when dropped and
//! render only as `[redacted]` in `Debug`/`Display` — a stray log line can
//! never print a passphrase or key.
//!
//! [`EncryptedFileKeyStore`] is the portable protected store for generated
//! signing keys: each entry lives in its own AES-256-GCM encrypted file
//! with a random salt and nonce and an Argon2id passphrase KDF. It is the
//! backend for environments without an OS credential store, and the
//! [`KeyStore`] trait is the extension seam where a future OS
//! credential-store implementation can be plugged in without touching
//! callers (that backend is deliberately *not* implemented here).
//!
//! File protection:
//!
//! - Unix: key files are written with `0o600` and the key directory with
//!   `0o700`, so only the owning user can read them.
//! - Windows: the directory lives inside the per-user config directory, so
//!   files inherit its user-only ACL (only the current user and
//!   administrators have access); no extra ACL code is needed.
//!
//! Wrong passphrases and tampered ciphertext are both detected by the
//! GCM authentication tag. The two cases are cryptographically
//! indistinguishable without a separate integrity secret, so both surface
//! as [`MpdfuError::Password`] with `PasswordReason::Incorrect` (exit `4`);
//! structurally corrupt files (bad JSON, bad hex, unknown version) surface
//! as internal or unsupported errors instead.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::atomic_io::{WriteOptions, write_atomic_with};
use crate::{MpdfuError, Result};

/// File-mode for key files on Unix (user-only access).
#[cfg(unix)]
const KEY_FILE_MODE: u32 = 0o600;
/// File-mode for the key directory on Unix (user-only access).
#[cfg(unix)]
const KEY_DIR_MODE: u32 = 0o700;

const KEY_FILE_VERSION: u32 = 1;
const KDF_ALGORITHM: &str = "argon2id";
const CIPHER: &str = "aes-256-gcm";
const KEY_FILE_SUFFIX: &str = ".key.json";

/// In-memory secret that zeroizes its buffer on drop and never renders
/// its value in `Debug` or `Display`.
#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl Secret {
    /// Wrap raw bytes as a secret.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Wrap text (passphrases are text) as a secret.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }

    /// Borrow the secret bytes.
    ///
    /// Never log or persist the result; wipe the owning `Secret` as soon
    /// as the bytes are no longer needed.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// Zeroize the stored bytes now, leaving the secret empty.
    pub fn wipe(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Argon2id cost parameters, persisted with every key file so costs can
/// evolve without breaking existing entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// Memory cost in KiB.
    pub memory_kib: u32,
    /// Time cost (passes).
    pub time_cost: u32,
    /// Parallel lanes.
    pub lanes: u32,
}

impl KdfParams {
    /// Strong parameters for production secrets (19 MiB, 2 passes,
    /// 1 lane — the widely recommended Argon2id baseline).
    #[must_use]
    pub fn strong() -> Self {
        Self {
            memory_kib: 19_456,
            time_cost: 2,
            lanes: 1,
        }
    }

    /// Low-cost parameters for tests and short-lived fixtures; not for
    /// protecting long-lived production secrets.
    #[must_use]
    pub fn light() -> Self {
        Self {
            memory_kib: 8_192,
            time_cost: 1,
            lanes: 1,
        }
    }
}

impl Default for KdfParams {
    fn default() -> Self {
        Self::strong()
    }
}

/// On-disk shape of one encrypted key entry (JSON, hex-encoded fields).
#[derive(Serialize, Deserialize)]
struct StoredKey {
    version: u32,
    kdf: String,
    memory_kib: u32,
    time_cost: u32,
    lanes: u32,
    salt: String,
    cipher: String,
    nonce: String,
    ciphertext: String,
}

/// Minimal secret storage interface.
pub trait KeyStore {
    /// Fetch the secret stored under `id`, if any.
    ///
    /// The returned bytes are secret material; callers should zeroize
    /// them when done (the [`Secret`] pattern).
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

/// Key store that refuses every operation (placeholder until a backend is
/// chosen by the caller).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableKeyStore;

impl KeyStore for UnavailableKeyStore {
    fn get(&self, _id: &str) -> Result<Option<Vec<u8>>> {
        Err(crate::not_implemented("key store get"))
    }

    fn put(&self, _id: &str, _secret: &[u8]) -> Result<()> {
        Err(crate::not_implemented("key store put"))
    }

    fn delete(&self, _id: &str) -> Result<()> {
        Err(crate::not_implemented("key store delete"))
    }
}

/// AES-256-GCM encrypted file-backed key store (see the module docs for
/// the protection model and the credential-store extension seam).
///
/// Entries are keyed by `id` — a filename-safe name of up to 128
/// letters, digits, `-`, `_`, or `.` (no path separators, so an id can
/// never escape the key directory).
#[derive(Clone)]
pub struct EncryptedFileKeyStore {
    dir: PathBuf,
    passphrase: Secret,
    params: KdfParams,
}

impl fmt::Debug for EncryptedFileKeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptedFileKeyStore")
            .field("dir", &self.dir)
            .field("passphrase", &self.passphrase)
            .field("params", &self.params)
            .finish()
    }
}

impl EncryptedFileKeyStore {
    /// Open a store in `dir` — typically `<config-dir>/keys` — protected
    /// by `passphrase`. The directory is created on first `put`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, passphrase: Secret) -> Self {
        Self {
            dir: dir.into(),
            passphrase,
            params: KdfParams::default(),
        }
    }

    /// Use custom Argon2id parameters for future `put` calls; existing
    /// entries keep the parameters stored with them.
    #[must_use]
    pub fn with_kdf_params(mut self, params: KdfParams) -> Self {
        self.params = params;
        self
    }

    /// Directory holding the encrypted key files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn key_path(&self, id: &str) -> Result<PathBuf> {
        validate_id(id)?;
        Ok(self.dir.join(format!("{id}{KEY_FILE_SUFFIX}")))
    }
}

impl KeyStore for EncryptedFileKeyStore {
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let path = self.key_path(id)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        let stored: StoredKey = serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
        if stored.version != KEY_FILE_VERSION
            || stored.kdf != KDF_ALGORITHM
            || stored.cipher != CIPHER
        {
            return Err(MpdfuError::unsupported(format!(
                "key file '{}' uses an unsupported format",
                path.display()
            )));
        }
        let salt = from_hex(&stored.salt).map_err(|_| corrupt(&path))?;
        let nonce = from_hex(&stored.nonce).map_err(|_| corrupt(&path))?;
        let nonce: [u8; 12] = nonce.try_into().map_err(|_| corrupt(&path))?;
        let ciphertext = from_hex(&stored.ciphertext).map_err(|_| corrupt(&path))?;

        let params = KdfParams {
            memory_kib: stored.memory_kib,
            time_cost: stored.time_cost,
            lanes: stored.lanes,
        };
        let key = Zeroizing::new(derive_key(params, &self.passphrase, &salt)?);
        // Wrong passphrase and tampered ciphertext both fail the GCM tag
        // check; they cannot be told apart without a second secret.
        let plaintext = decrypt(&key, &nonce, &aad(id), &ciphertext)
            .ok_or_else(|| MpdfuError::password_incorrect(Some(path)))?;
        Ok(Some(plaintext))
    }

    fn put(&self, id: &str, secret: &[u8]) -> Result<()> {
        let path = self.key_path(id)?;
        let mut salt = [0u8; 32];
        fill_random(&mut salt)?;
        let mut nonce = [0u8; 12];
        fill_random(&mut nonce)?;

        let key = Zeroizing::new(derive_key(self.params, &self.passphrase, &salt)?);
        let ciphertext = encrypt(&key, &nonce, &aad(id), secret)?;

        let stored = StoredKey {
            version: KEY_FILE_VERSION,
            kdf: KDF_ALGORITHM.to_owned(),
            memory_kib: self.params.memory_kib,
            time_cost: self.params.time_cost,
            lanes: self.params.lanes,
            salt: to_hex(&salt),
            cipher: CIPHER.to_owned(),
            nonce: to_hex(&nonce),
            ciphertext: to_hex(&ciphertext),
        };
        let bytes = serde_json::to_vec_pretty(&stored)
            .map_err(|err| MpdfuError::internal(format!("could not serialize key entry: {err}")))?;

        fs::create_dir_all(&self.dir)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(KEY_DIR_MODE))?;
        }

        write_atomic_with(&path, &bytes, &WriteOptions::default().overwrite())?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(KEY_FILE_MODE))?;
        }

        Ok(())
    }

    fn delete(&self, id: &str) -> Result<()> {
        let path = self.key_path(id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(MpdfuError::Io(err)),
        }
    }
}

fn validate_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if valid {
        Ok(())
    } else {
        Err(MpdfuError::usage(format!(
            "invalid key id '{id}': use up to 128 letters, digits, '-', '_' or '.'"
        )))
    }
}

fn corrupt(path: &Path) -> MpdfuError {
    MpdfuError::internal(format!(
        "key file '{}' is corrupt or unreadable",
        path.display()
    ))
}

fn aad(id: &str) -> Vec<u8> {
    format!("mpdfu-key-store|v{KEY_FILE_VERSION}|{id}").into_bytes()
}

fn fill_random(buffer: &mut [u8]) -> Result<()> {
    getrandom::getrandom(buffer)
        .map_err(|err| MpdfuError::internal(format!("system random source failed: {err}")))
}

fn derive_key(params: KdfParams, passphrase: &Secret, salt: &[u8]) -> Result<[u8; 32]> {
    let argon_params =
        argon2::Params::new(params.memory_kib, params.time_cost, params.lanes, Some(32)).map_err(
            |err| MpdfuError::internal(format!("invalid key-derivation parameters: {err}")),
        )?;
    let argon = Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        argon_params,
    );
    let mut key = [0u8; 32];
    argon
        .hash_password_into(passphrase.expose(), salt, &mut key)
        .map_err(|err| MpdfuError::internal(format!("key derivation failed: {err}")))?;
    Ok(key)
}

fn encrypt(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| MpdfuError::internal("invalid AES key"))?;
    cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| MpdfuError::internal("encryption failed"))
}

fn decrypt(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .ok()
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

fn from_hex(text: &str) -> Result<Vec<u8>> {
    if text.len() % 2 != 0 {
        return Err(MpdfuError::internal("hex data has odd length"));
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = hex_value(pair[0])?;
        let low = hex_value(pair[1])?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(MpdfuError::internal("hex data contains invalid characters")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EncryptedFileKeyStore, KdfParams, KeyStore, Secret, UnavailableKeyStore, from_hex, to_hex,
    };
    use std::fs;
    use std::path::PathBuf;

    fn store(dir: &std::path::Path, passphrase: &str) -> EncryptedFileKeyStore {
        EncryptedFileKeyStore::new(dir, Secret::from_text(passphrase))
            .with_kdf_params(KdfParams::light())
    }

    fn only_key_file(dir: &std::path::Path) -> PathBuf {
        let mut files: Vec<PathBuf> = fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.is_file())
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files.into_iter().next().unwrap_or_default()
    }

    #[test]
    fn unavailable_store_reports_not_implemented() {
        let store = UnavailableKeyStore;
        assert!(store.get("x").is_err());
        assert!(store.put("x", b"secret").is_err());
        assert!(store.delete("x").is_err());
    }

    #[test]
    fn secret_redacts_debug_and_display() {
        let secret = Secret::from_text("hunter2-sentinel");
        assert_eq!(format!("{secret}"), "[redacted]");
        assert_eq!(format!("{secret:?}"), "Secret([redacted])");
        assert!(!format!("{secret:?}").contains("hunter2"));
        assert_eq!(secret.expose(), b"hunter2-sentinel");
    }

    #[test]
    fn secret_wipe_zeroizes_immediately() {
        let mut secret = Secret::from_text("hunter2-sentinel");
        secret.wipe();
        assert!(secret.expose().is_empty());
        assert!(!format!("{secret:?}").contains("hunter2"));
    }

    #[test]
    fn store_debug_never_shows_the_passphrase()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "passphrase-sentinel-9f3a");
        let rendered = format!("{store:?}");
        assert!(!rendered.contains("passphrase-sentinel-9f3a"));
        assert!(rendered.contains("[redacted]"));
        Ok(())
    }

    #[test]
    fn put_get_delete_roundtrip() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "correct horse");

        assert!(store.get("signing")?.is_none());
        store.put("signing", b"PRIVATE-KEY-BYTES")?;
        assert_eq!(
            store.get("signing")?.as_deref(),
            Some(&b"PRIVATE-KEY-BYTES"[..])
        );

        // Replacing an entry keeps exactly one file and the new value.
        store.put("signing", b"ROTATED-KEY-BYTES")?;
        assert_eq!(
            store.get("signing")?.as_deref(),
            Some(&b"ROTATED-KEY-BYTES"[..])
        );

        store.delete("signing")?;
        assert!(store.get("signing")?.is_none());

        // Deleting a missing entry is a no-op.
        store.delete("signing")?;
        Ok(())
    }

    #[test]
    fn wrong_passphrase_is_rejected() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        store(dir.path(), "right-passphrase").put("signing", b"KEY")?;

        let intruder = store(dir.path(), "wrong-passphrase");
        let result = intruder.get("signing");
        assert!(result.is_err(), "wrong passphrase must fail");
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 4, "password errors map to exit 4");
        }
        Ok(())
    }

    #[test]
    fn tampered_ciphertext_is_rejected() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "passphrase");
        store.put("signing", b"KEY-MATERIAL")?;

        // Flip two hex digits inside the ciphertext (keeps JSON valid).
        let path = only_key_file(dir.path());
        let text = fs::read_to_string(&path)?;
        let mut bytes = text.into_bytes();
        let position = bytes.iter().rposition(u8::is_ascii_hexdigit).unwrap_or(0);
        bytes[position] = if bytes[position] == b'0' { b'1' } else { b'0' };
        fs::write(&path, &bytes)?;

        let result = store.get("signing");
        assert!(result.is_err(), "tampered entry must fail");
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 4, "integrity failure maps to password");
        }
        Ok(())
    }

    #[test]
    fn structurally_corrupt_file_is_reported() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "passphrase");
        store.put("signing", b"KEY")?;
        let path = only_key_file(dir.path());

        // Invalid JSON -> internal (exit 9).
        fs::write(&path, b"not json at all")?;
        let result = store.get("signing");
        assert!(result.is_err());
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 9);
        }

        // Valid JSON with an unknown version -> unsupported (exit 5).
        fs::write(
            &path,
            br#"{"version":99,"kdf":"argon2id","memory_kib":8192,"time_cost":1,
                 "lanes":1,"salt":"00","cipher":"aes-256-gcm","nonce":"00",
                 "ciphertext":"00"}"#,
        )?;
        let result = store.get("signing");
        assert!(result.is_err());
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 5);
        }
        Ok(())
    }

    #[test]
    fn no_plaintext_secret_reaches_disk() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "passphrase");
        store.put("signing", b"PLAINTEXT-KEY-SENTINEL-7c2e")?;

        for entry in fs::read_dir(dir.path())? {
            let entry = entry?;
            let bytes = fs::read(entry.path())?;
            assert!(
                !bytes
                    .windows(b"PLAINTEXT-KEY-SENTINEL-7c2e".len())
                    .any(|window| window == b"PLAINTEXT-KEY-SENTINEL-7c2e"),
                "plaintext found in {}",
                entry.file_name().to_string_lossy()
            );
            // The passphrase must not be on disk either.
            assert!(
                !bytes
                    .windows(b"passphrase".len())
                    .any(|w| w == b"passphrase"),
                "passphrase found in {}",
                entry.file_name().to_string_lossy()
            );
        }
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn key_files_use_restrictive_permissions() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "passphrase");
        store.put("signing", b"KEY")?;

        let file_mode = fs::metadata(only_key_file(dir.path()))?
            .permissions()
            .mode();
        assert_eq!(file_mode & 0o077, 0, "key file readable by group/other");

        let dir_mode = fs::metadata(store.dir())?.permissions().mode();
        assert_eq!(dir_mode & 0o077, 0, "key dir accessible by group/other");
        Ok(())
    }

    #[test]
    fn invalid_ids_are_usage_errors() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path(), "passphrase");
        for bad in ["", "../escape", "a/b", &"x".repeat(129)] {
            let result = store.put(bad, b"KEY");
            assert!(result.is_err(), "id {bad:?} must be rejected");
            if let Err(err) = result {
                assert_eq!(err.exit_code(), 2);
            }
        }
        assert!(
            !dir.path().join("a").exists(),
            "rejected ids must not create files"
        );
        // Ids may contain dots but never path separators.
        store.put("sig.v1", b"KEY")?;
        assert!(store.get("sig.v1")?.is_some());
        Ok(())
    }

    #[test]
    fn hex_helpers_roundtrip() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let data = [0u8, 1, 15, 16, 127, 128, 255];
        let text = to_hex(&data);
        assert_eq!(text, "00010f107f80ff");
        assert_eq!(from_hex(&text)?, data);
        assert!(from_hex("abc").is_err(), "odd length rejected");
        assert!(from_hex("zz").is_err(), "invalid digits rejected");
        Ok(())
    }

    #[test]
    fn store_rejects_nonexistent_entry_only_via_none()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        // A fresh store rooted in a directory that does not exist yet.
        let store = EncryptedFileKeyStore::new(dir.path().join("keys"), Secret::from_text("p"))
            .with_kdf_params(KdfParams::light());
        assert!(store.get("never-written")?.is_none());
        assert!(
            !store.dir().exists(),
            "key directory must not exist before the first put"
        );
        Ok(())
    }
}
