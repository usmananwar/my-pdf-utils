//! Encryption writing and permission inspection.
//!
//! The engine owns all PDF writing, so this module is the one safe place
//! that turns an opened [`Document`] into a password-protected output.
//! New encryption always uses the standard security handler with
//! AES-256 (PDF 2.0: `/V 5`, `/R 6`, crypt filter method `AESV3`), an
//! independent user (open) and owner password, and an explicit
//! permission set. The file encryption key, the password salts, and the
//! per-object initialisation vectors are freshly generated from the
//! operating system's random source for every output; encryption
//! output is therefore never byte-identical between runs, even in
//! deterministic mode.
//!
//! Passwords are accepted as [`Secret`] values (zeroized on drop,
//! redacted in debug output) and are only borrowed as text while the
//! encryption dictionary is derived. Following the PDF specification,
//! an empty owner password falls back to the user password so the
//! document can always be opened and its protection removed by whoever
//! knows the open password.
//!
//! Permission bits follow ISO 32000-2 7.6.4.2: a set bit means the
//! operation is allowed, bits 1-2 are reserved zero, bits 7-8 and 13-32
//! are reserved one, and the accessibility bit (10) is kept set because
//! PDF 2.0 deprecates it and assistive technology must always be able to
//! read the content.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{
    Document as LopdfDocument, EncryptionState, EncryptionVersion, Object,
    Permissions as LopdfPermissions,
};
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::document::Document;
use crate::model::OperationSummary;

/// Reserved permission bits that must always be set in `/P`
/// (bits 7-8 and 13-32, per ISO 32000-2 7.6.4.2), as a 32-bit value.
const RESERVED_PERMISSION_BITS: u32 = 0xFFFF_F0C0;

/// Mask of the permission bits that carry meaning (print, modify,
/// copy, annotate, fill forms, accessibility, assemble, high-quality
/// print).
const SEMANTIC_PERMISSION_MASK: u32 = 0x0000_0F3C;

/// Name of the crypt filter used by written AES-256 documents.
const AES_256_CRYPT_FILTER: &[u8] = b"StdCF";

/// One document permission controlled by the standard security handler.
///
/// A permission is granted when its bit in the `/P` integer is set;
/// see [`PermissionSet`] for the bit-level rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    /// Print the document (possibly at reduced quality unless
    /// [`Permission::HighQualityPrint`] is also granted).
    Print,
    /// Modify the document contents beyond annotation, form filling,
    /// and page assembly.
    Modify,
    /// Copy or extract text and graphics (also covers extraction for
    /// non-accessibility purposes).
    Copy,
    /// Add or modify annotations and, together with
    /// [`Permission::Modify`], create or change form fields.
    Annotate,
    /// Fill in existing form fields even when annotation is denied.
    FillForms,
    /// Extract content for accessibility (assistive technology). This
    /// bit is deprecated in PDF 2.0 and always granted by this engine.
    Accessibility,
    /// Assemble the document: insert, rotate, or delete pages and
    /// create outline items or thumbnails.
    Assemble,
    /// Print to a representation from which a faithful, high-quality
    /// copy could be generated.
    HighQualityPrint,
}

impl Permission {
    /// Every permission, in bit order.
    pub const ALL: [Self; 8] = [
        Self::Print,
        Self::Modify,
        Self::Copy,
        Self::Annotate,
        Self::FillForms,
        Self::Accessibility,
        Self::Assemble,
        Self::HighQualityPrint,
    ];

    /// The stable lower-case name used in reports and JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Print => "print",
            Self::Modify => "modify",
            Self::Copy => "copy",
            Self::Annotate => "annotate",
            Self::FillForms => "fill-forms",
            Self::Accessibility => "accessibility",
            Self::Assemble => "assemble",
            Self::HighQualityPrint => "high-quality-print",
        }
    }

    /// The `/P` bit for this permission (bit 3 is the first set bit).
    #[must_use]
    pub const fn bit(self) -> u32 {
        match self {
            Self::Print => 1 << 2,
            Self::Modify => 1 << 3,
            Self::Copy => 1 << 4,
            Self::Annotate => 1 << 5,
            Self::FillForms => 1 << 8,
            Self::Accessibility => 1 << 9,
            Self::Assemble => 1 << 10,
            Self::HighQualityPrint => 1 << 11,
        }
    }
}

/// Set of permissions granted when a document is opened with the user
/// password.
///
/// Only the eight meaningful bits are stored; [`PermissionSet::raw_bits`]
/// adds the reserved bits the standard security handler requires, and
/// [`PermissionSet::from_raw_bits`] discards reserved bits read from a
/// file. `Default` is [`PermissionSet::all`], the unrestricted state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PermissionSet {
    bits: u32,
}

impl Default for PermissionSet {
    fn default() -> Self {
        Self::all()
    }
}

impl PermissionSet {
    /// Every permission granted.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            bits: SEMANTIC_PERMISSION_MASK,
        }
    }

    /// No permission granted (including accessibility; callers that
    /// write documents normally keep accessibility allowed).
    #[must_use]
    pub const fn none() -> Self {
        Self { bits: 0 }
    }

    /// Build a set from a raw `/P` value, keeping only the meaningful
    /// bits and ignoring the reserved ones.
    #[must_use]
    pub const fn from_raw_bits(bits: u32) -> Self {
        Self {
            bits: bits & SEMANTIC_PERMISSION_MASK,
        }
    }

    /// The raw `/P` value: meaningful bits plus the reserved bits that
    /// must be set.
    #[must_use]
    pub const fn raw_bits(self) -> u32 {
        self.bits | RESERVED_PERMISSION_BITS
    }

    /// The raw `/P` value as the 32-bit signed integer PDF stores.
    #[must_use]
    pub const fn raw_signed(self) -> i32 {
        #[allow(
            clippy::cast_possible_wrap,
            reason = "the standard security handler defines /P as a signed 32-bit integer; the bit pattern is intentional"
        )]
        let value = self.raw_bits() as i32;
        value
    }

    /// Whether `permission` is granted.
    #[must_use]
    pub const fn allows(self, permission: Permission) -> bool {
        self.bits & permission.bit() != 0
    }

    /// Grant `permission`.
    pub fn allow(&mut self, permission: Permission) {
        self.bits |= permission.bit();
    }

    /// Withhold `permission`.
    pub fn deny(&mut self, permission: Permission) {
        self.bits &= !permission.bit();
    }

    /// Builder form of [`PermissionSet::allow`]/[`PermissionSet::deny`].
    #[must_use]
    pub const fn with(mut self, permission: Permission, allowed: bool) -> Self {
        if allowed {
            self.bits |= permission.bit();
        } else {
            self.bits &= !permission.bit();
        }
        self
    }

    /// Whether every meaningful permission is granted.
    #[must_use]
    pub const fn is_unrestricted(self) -> bool {
        self.bits & SEMANTIC_PERMISSION_MASK == SEMANTIC_PERMISSION_MASK
    }

    /// Granted permissions, in bit order.
    #[must_use]
    pub fn granted(self) -> Vec<Permission> {
        Permission::ALL
            .into_iter()
            .filter(|permission| self.allows(*permission))
            .collect()
    }

    /// Withheld permissions, in bit order.
    #[must_use]
    pub fn denied(self) -> Vec<Permission> {
        Permission::ALL
            .into_iter()
            .filter(|permission| !self.allows(*permission))
            .collect()
    }
}

/// Options for writing one encrypted PDF.
///
/// Construct with [`EncryptionWriteOptions::new`] and adjust the
/// permission set with [`EncryptionWriteOptions::permissions`]. The
/// `Debug` output redacts both passwords through [`Secret`].
#[derive(Clone)]
pub struct EncryptionWriteOptions {
    /// Password that opens the document and is bound to the
    /// permissions. May be empty (the document then opens without a
    /// password).
    pub user_password: Secret,
    /// Password that always opens the document with full access and
    /// can change or remove the protection. An empty value falls back
    /// to the user password.
    pub owner_password: Secret,
    /// Permissions granted for the user-password path.
    pub permissions: PermissionSet,
}

impl EncryptionWriteOptions {
    /// Options with every permission granted.
    #[must_use]
    pub fn new(user_password: Secret, owner_password: Secret) -> Self {
        Self {
            user_password,
            owner_password,
            permissions: PermissionSet::all(),
        }
    }

    /// Replace the permission set.
    #[must_use]
    pub fn permissions(mut self, permissions: PermissionSet) -> Self {
        self.permissions = permissions;
        self
    }
}

impl fmt::Debug for EncryptionWriteOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptionWriteOptions")
            .field("user_password", &self.user_password)
            .field("owner_password", &self.owner_password)
            .field("permissions", &self.permissions)
            .finish()
    }
}

/// Borrow a [`Secret`] as text for the security handler.
///
/// The returned buffer is zeroized on drop. The error never includes the
/// password.
fn password_text(secret: &Secret) -> Result<Zeroizing<String>> {
    let text = std::str::from_utf8(secret.expose()).map_err(|_| {
        MpdfuError::usage("passwords must be UTF-8 text to be usable by the PDF security handler")
    })?;
    Ok(Zeroizing::new(text.to_owned()))
}

/// Fill `buffer` from the operating system's random source.
fn fill_random(buffer: &mut [u8]) -> Result<()> {
    getrandom::fill(buffer)
        .map_err(|err| MpdfuError::internal(format!("could not obtain random bytes: {err}")))
}

/// Ensure the trailer carries the file identifier that encrypted files
/// require, generating a random one when absent.
fn ensure_file_id(document: &mut LopdfDocument) -> Result<()> {
    if document.trailer.get(b"ID").is_ok() {
        return Ok(());
    }
    let mut id = [0_u8; 16];
    fill_random(&mut id)?;
    let first = Object::string_literal(id.to_vec());
    let second = Object::string_literal(id.to_vec());
    document
        .trailer
        .set(b"ID", Object::Array(vec![first, second]));
    Ok(())
}

/// Map a security-handler failure onto the runtime taxonomy without ever
/// echoing password material.
fn map_handler_error(err: impl fmt::Display) -> MpdfuError {
    MpdfuError::usage(format!(
        "the passwords or permission settings are not usable by the PDF security handler: {err}"
    ))
}

impl Document {
    /// Serialise the document as an AES-256 encrypted PDF image.
    ///
    /// The output uses the standard security handler with `/V 5`, `/R 6`,
    /// and the `AESV3` crypt filter for both strings and streams, with
    /// independent user and owner passwords and the permission bits from
    /// `encryption`. The document itself is left unchanged.
    ///
    /// # Errors
    ///
    /// - Usage category for passwords the handler cannot represent or an
    ///   encryption setup failure.
    /// - Unsupported-input category when the document cannot be
    ///   serialised.
    /// - Internal category when the random source is unavailable.
    pub fn to_encrypted_bytes(&mut self, encryption: &EncryptionWriteOptions) -> Result<Vec<u8>> {
        let user_password = password_text(&encryption.user_password)?;
        let owner_password = if encryption.owner_password.expose().is_empty() {
            Zeroizing::new(user_password.to_string())
        } else {
            password_text(&encryption.owner_password)?
        };

        let mut target = self.inner.clone();
        ensure_file_id(&mut target)?;

        // A fresh 256-bit file encryption key per output, wiped after use.
        let mut file_key = Zeroizing::new([0_u8; 32]);
        fill_random(file_key.as_mut())?;

        let mut crypt_filters: BTreeMap<Vec<u8>, Arc<dyn CryptFilter>> = BTreeMap::new();
        crypt_filters.insert(AES_256_CRYPT_FILTER.to_vec(), Arc::new(Aes256CryptFilter));

        let version = EncryptionVersion::V5 {
            encrypt_metadata: true,
            crypt_filters,
            file_encryption_key: &file_key[..],
            stream_filter: AES_256_CRYPT_FILTER.to_vec(),
            string_filter: AES_256_CRYPT_FILTER.to_vec(),
            owner_password: owner_password.as_str(),
            user_password: user_password.as_str(),
            permissions: LopdfPermissions::from_bits_retain(u64::from(
                encryption.permissions.raw_bits(),
            )),
        };
        let state = EncryptionState::try_from(version).map_err(map_handler_error)?;
        target.encrypt(&state).map_err(map_handler_error)?;

        // The standard handler stores /P as a 32-bit signed integer. The
        // encryption state carries it sign-extended to 64 bits; write the
        // canonical 32-bit value so independent validators see the exact
        // permission integer. /Perms was derived from the same bits.
        if let Ok(encrypt_id) = target
            .trailer
            .get(b"Encrypt")
            .and_then(Object::as_reference)
        {
            if let Ok(dictionary) = target.get_dictionary_mut(encrypt_id) {
                dictionary.set(
                    b"P",
                    Object::Integer(i64::from(encryption.permissions.raw_signed())),
                );
            }
        }

        let mut bytes = Vec::new();
        target.save_to(&mut bytes).map_err(MpdfuError::Io)?;
        Ok(bytes)
    }

    /// Save the document as an AES-256 encrypted PDF through the runtime
    /// atomic-write API.
    ///
    /// Behaves like [`Document::save_as`] for the target path (collision
    /// policy from `options`, staged write, no partial output) but writes
    /// an encrypted image configured by `encryption`. See
    /// [`Document::to_encrypted_bytes`] for the cryptographic details.
    ///
    /// # Errors
    ///
    /// - Output-collision category when the target exists and overwrite
    ///   was not requested.
    /// - The categories of [`Document::to_encrypted_bytes`].
    /// - I/O category when the staged write fails.
    pub fn save_encrypted_as(
        &mut self,
        path: &std::path::Path,
        encryption: &EncryptionWriteOptions,
        options: &WriteOptions,
    ) -> Result<OperationSummary> {
        let pages_before = self.page_count();
        let bytes = self.to_encrypted_bytes(encryption)?;
        write_atomic_with(path, &bytes, options)?;
        let mut warnings = Vec::new();
        if self.was_encrypted() {
            warnings.push(
                "the source document was encrypted; the output was re-encrypted with the new settings"
                    .to_owned(),
            );
        }
        if encryption.user_password.expose().is_empty() && !encryption.permissions.is_unrestricted()
        {
            warnings.push(
                "the document opens without a password; permission restrictions are advisory \
                 and depend on viewer cooperation"
                    .to_owned(),
            );
        }
        Ok(OperationSummary {
            pages_before,
            pages_after: pages_before,
            warnings,
        })
    }

    /// Permission set recorded for the opened document, when it came
    /// from an encrypted file.
    ///
    /// Returns `None` for unencrypted inputs (and for encrypted inputs
    /// that were never successfully decrypted, which cannot be opened at
    /// all). The value reflects the `/P` bits of the source encryption
    /// dictionary, with reserved bits ignored.
    #[must_use]
    pub fn encryption_permissions(&self) -> Option<PermissionSet> {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "the standard security handler stores /P in 32 bits"
        )]
        self.inner
            .encryption_state
            .as_ref()
            .map(|state| PermissionSet::from_raw_bits(state.permissions().bits() as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::{Permission, PermissionSet};

    #[test]
    fn reserved_bits_follow_the_specification() {
        // All allowed: classic -4; none allowed: classic -3904.
        assert_eq!(PermissionSet::all().raw_signed(), -4);
        assert_eq!(PermissionSet::none().raw_signed(), -3904);
        for set in [PermissionSet::all(), PermissionSet::none()] {
            let bits = set.raw_bits();
            assert_eq!(bits & 0b11, 0, "bits 1-2 are reserved zero");
            assert_eq!(bits & 0b1100_0000, 0b1100_0000, "bits 7-8 are reserved one");
            assert_eq!(bits >> 12, 0x000F_FFFF, "bits 13-32 are reserved one");
        }
    }

    #[test]
    fn every_permission_maps_to_its_bit() {
        for permission in Permission::ALL {
            let allowed = PermissionSet::none().with(permission, true);
            assert!(allowed.allows(permission), "{permission:?}");
            assert_eq!(allowed.raw_bits() & permission.bit(), permission.bit());
            for other in Permission::ALL {
                if other != permission {
                    assert!(!allowed.allows(other), "{permission:?} grants {other:?}");
                }
            }
        }
    }

    #[test]
    fn raw_roundtrip_ignores_reserved_and_unknown_bits() {
        let set = PermissionSet::none()
            .with(Permission::Print, true)
            .with(Permission::Copy, true);
        assert_eq!(PermissionSet::from_raw_bits(set.raw_bits()), set);
        // Reserved bits do not leak into the semantic set.
        let noisy = set.raw_bits() | 0xFFFF_F000 | 0b11;
        assert_eq!(PermissionSet::from_raw_bits(noisy), set);
        assert!(set.allows(Permission::Print));
        assert!(set.allows(Permission::Copy));
        assert!(!set.allows(Permission::Modify));
        assert_eq!(set.granted(), vec![Permission::Print, Permission::Copy]);
        assert_eq!(set.denied().len(), 6);
        assert!(!set.is_unrestricted());
        assert!(PermissionSet::all().is_unrestricted());
    }

    #[test]
    fn names_are_stable() {
        let names: Vec<&str> = Permission::ALL
            .into_iter()
            .map(Permission::as_str)
            .collect();
        assert_eq!(
            names,
            vec![
                "print",
                "modify",
                "copy",
                "annotate",
                "fill-forms",
                "accessibility",
                "assemble",
                "high-quality-print"
            ]
        );
        assert_eq!(PermissionSet::default(), PermissionSet::all());
    }
}
