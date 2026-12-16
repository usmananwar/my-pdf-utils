//! Certificates, private keys, protected key storage, and local trust.
//!
//! Identities come from three sources: PKCS#12 bundles (`.p12`/`.pfx`,
//! password protected), PEM certificate/private-key pairs, or
//! self-signed generation. Whatever the source, a loaded identity keeps
//! its certificate chain and private key together in [`SignerMaterial`];
//! the private key is held as a parsed key type that zeroizes on drop
//! and is never rendered.
//!
//! Generated and imported identities can be kept in [`CertificateStore`],
//! which wraps the runtime's [`EncryptedFileKeyStore`] (AES-256-GCM,
//! Argon2id, user-only file permissions). Certificate metadata is only
//! readable with the store passphrase, because the whole entry is
//! encrypted.
//!
//! Trust is local and explicit: [`load_trust_anchors`] reads PEM files or
//! directories, and [`RevocationList`] reads a small JSON list of revoked
//! serial numbers or SHA-256 fingerprints. Nothing here touches the
//! network.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use der::{Decode, DecodePem, Encode, EncodePem};
use mpdfu_runtime::key_store::{EncryptedFileKeyStore, KdfParams, KeyStore, Secret};
use mpdfu_runtime::{MpdfuError, Result};
use p256::ecdsa::{
    Signature as P256Signature, SigningKey as P256SigningKey, VerifyingKey as P256VerifyingKey,
};
use p256::elliptic_curve::Generate;
use rand::{RngExt, rng};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::{
    Pkcs1v15Sign, Signature as RsaSignature, SigningKey as RsaSigningKey,
    VerifyingKey as RsaVerifyingKey,
};
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use rsa::traits::PublicKeyParts;
use rsa::{PrivateKey as RsaPrivateKey, PublicKey as RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha384, Sha512};
use signature::hazmat::PrehashVerifier;
use signature::{Keypair, SignatureEncoding, Signer};
use spki::DecodePublicKey;
use x509_cert::Certificate;
use x509_cert::attr::AttributeTypeAndValue;
use x509_cert::builder::{Builder, CertificateBuilder, Profile};
use x509_cert::der::asn1::{Any, Utf8StringRef};
use x509_cert::ext::ToExtension;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, KeyUsage, KeyUsages, SubjectKeyIdentifier,
};
use x509_cert::name::{Name, RdnSequence, RelativeDistinguishedName};
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{EncodePublicKey, SubjectPublicKeyInfoOwned};
use x509_cert::time::Validity;

/// Version of the payload stored inside one encrypted key-store entry.
const STORED_CERTIFICATE_VERSION: u32 = 1;

/// File suffix used by the runtime key store.
const KEY_FILE_SUFFIX: &str = ".key.json";

/// OIDs used when building distinguished names.
mod oids {
    pub const COMMON_NAME: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("2.5.4.3");
    pub const COUNTRY: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("2.5.4.6");
    pub const LOCALITY: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("2.5.4.7");
    pub const STATE: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("2.5.4.8");
    pub const ORGANIZATION: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("2.5.4.10");
    pub const ORGANIZATIONAL_UNIT: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("2.5.4.11");
    pub const EMAIL: der::asn1::ObjectIdentifier =
        der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.1");
}

/// Digest algorithms supported by the signing stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DigestAlgorithm {
    /// SHA-256 (the signing default).
    Sha256,
    /// SHA-384 (verification only).
    Sha384,
    /// SHA-512 (verification only).
    Sha512,
}

impl DigestAlgorithm {
    /// Stable lower-case name used in reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }

    /// The digest OID.
    #[must_use]
    pub const fn oid(self) -> der::asn1::ObjectIdentifier {
        match self {
            Self::Sha256 => der::asn1::ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1"),
            Self::Sha384 => der::asn1::ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2"),
            Self::Sha512 => der::asn1::ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3"),
        }
    }

    /// Hash `data` with this digest.
    #[must_use]
    pub fn hash(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => Sha256::digest(data).to_vec(),
            Self::Sha384 => Sha384::digest(data).to_vec(),
            Self::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    /// Digest for an OID, when supported.
    #[must_use]
    pub fn from_oid(oid: der::asn1::ObjectIdentifier) -> Option<Self> {
        if oid == Self::Sha256.oid() {
            Some(Self::Sha256)
        } else if oid == Self::Sha384.oid() {
            Some(Self::Sha384)
        } else if oid == Self::Sha512.oid() {
            Some(Self::Sha512)
        } else {
            None
        }
    }
}

/// Key algorithm for generated certificates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeyAlgorithm {
    /// RSA (2048-bit by default, 4096 maximum).
    #[default]
    Rsa,
    /// ECDSA over NIST P-256.
    EcdsaP256,
}

impl KeyAlgorithm {
    /// Stable lower-case name used in reports and CLI flags.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rsa => "rsa",
            Self::EcdsaP256 => "ecdsa-p256",
        }
    }

    /// Parse a CLI/report name (`rsa`, `ecdsa`, `p256`, `ecdsa-p256`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "rsa" => Some(Self::Rsa),
            "ecdsa" | "p256" | "ecdsa-p256" => Some(Self::EcdsaP256),
            _ => None,
        }
    }
}

/// Subject fields for a generated self-signed certificate.
///
/// Only the common name is required; every other field is omitted from
/// the distinguished name when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateSubject {
    /// Common name (`CN`).
    pub common_name: String,
    /// Organization (`O`).
    pub organization: Option<String>,
    /// Organizational unit (`OU`).
    pub organizational_unit: Option<String>,
    /// Country (`C`), normally a two-letter code.
    pub country: Option<String>,
    /// State or province (`ST`).
    pub state: Option<String>,
    /// Locality (`L`).
    pub locality: Option<String>,
    /// Email address (`emailAddress`).
    pub email: Option<String>,
}

impl CertificateSubject {
    /// Subject with only a common name.
    #[must_use]
    pub fn new(common_name: impl Into<String>) -> Self {
        Self {
            common_name: common_name.into(),
            ..Self::default()
        }
    }

    /// Short display form: `CN=..., O=..., C=...`.
    #[must_use]
    pub fn display(&self) -> String {
        let mut parts = vec![format!("CN={}", self.common_name)];
        if let Some(organization) = &self.organization {
            parts.push(format!("O={organization}"));
        }
        if let Some(country) = &self.country {
            parts.push(format!("C={country}"));
        }
        parts.join(", ")
    }
}

/// Options for [`generate_self_signed`].
#[derive(Debug, Clone)]
pub struct SelfSignedOptions {
    /// Subject distinguished name.
    pub subject: CertificateSubject,
    /// Validity in days from now (1..=3650).
    pub validity_days: u32,
    /// Key algorithm.
    pub algorithm: KeyAlgorithm,
    /// RSA modulus size; clamped to 2048..=4096 and ignored for ECDSA.
    pub rsa_bits: usize,
    /// Label; defaults to the common name.
    pub label: Option<String>,
}

impl Default for SelfSignedOptions {
    fn default() -> Self {
        Self {
            subject: CertificateSubject::new("mpdfu signing certificate"),
            validity_days: 365,
            algorithm: KeyAlgorithm::Rsa,
            rsa_bits: 2048,
            label: None,
        }
    }
}

/// Parsed private key of one identity.
// RSA keys are inherently large; keeping both variants inline avoids
// indirection on the signing path.
#[allow(clippy::large_enum_variant)]
enum PrivateKeyMaterial {
    /// RSA key (PKCS#1 v1.5 signatures).
    Rsa(RsaPrivateKey),
    /// ECDSA P-256 key.
    EcdsaP256(P256SigningKey),
}

impl PrivateKeyMaterial {
    fn algorithm_name(&self) -> String {
        match self {
            Self::Rsa(key) => format!("RSA-{}", key.size() * 8),
            Self::EcdsaP256(_) => "ECDSA-P256".to_owned(),
        }
    }

    fn public_spki_der(&self) -> Result<Vec<u8>> {
        let spki = match self {
            Self::Rsa(key) => RsaVerifyingKey::<sha2::Sha256>::new(key.to_public_key())
                .to_public_key_der()
                .map_err(|err| {
                    MpdfuError::internal(format!("could not encode the public key: {err}"))
                })?,
            Self::EcdsaP256(key) => key.verifying_key().to_public_key_der().map_err(|err| {
                MpdfuError::internal(format!("could not encode the public key: {err}"))
            })?,
        };
        Ok(spki.as_bytes().to_vec())
    }

    fn to_pkcs8_pem(&self) -> Result<zeroize::Zeroizing<String>> {
        let pem = match self {
            Self::Rsa(key) => key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF),
            Self::EcdsaP256(key) => key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF),
        };
        pem.map_err(|err| MpdfuError::internal(format!("could not encode the private key: {err}")))
    }

    fn to_pkcs8_der(&self) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let der = match self {
            Self::Rsa(key) => key.to_pkcs8_der(),
            Self::EcdsaP256(key) => key.to_pkcs8_der(),
        };
        der.map(|document| zeroize::Zeroizing::new(document.as_bytes().to_vec()))
            .map_err(|err| MpdfuError::internal(format!("could not encode the private key: {err}")))
    }

    fn sign_sha256(&self, data: &[u8]) -> SignatureBytes {
        match self {
            Self::Rsa(key) => {
                let signer = RsaSigningKey::<sha2::Sha256>::new(key.clone());
                let signature: RsaSignature = signer.sign(data);
                SignatureBytes::RsaPkcs1(signature.to_vec())
            }
            Self::EcdsaP256(key) => {
                let signature: P256Signature = key.sign(data);
                let der = p256::ecdsa::DerSignature::from(signature);
                SignatureBytes::EcdsaP256Der(der.to_vec())
            }
        }
    }
}

/// Raw signature value produced by [`SignerMaterial`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureBytes {
    /// RSA PKCS#1 v1.5 over a SHA-256 digest.
    RsaPkcs1(Vec<u8>),
    /// DER-encoded ECDSA P-256 signature.
    EcdsaP256Der(Vec<u8>),
}

/// A certificate chain plus its private key.
///
/// The leaf certificate is first in [`SignerMaterial::chain`]. `Debug`
/// prints only the label and the leaf subject, never key material.
pub struct SignerMaterial {
    /// Certificate chain, leaf first.
    pub chain: Vec<Certificate>,
    /// Label for reports and key-store entries.
    pub label: String,
    private_key: PrivateKeyMaterial,
}

impl std::fmt::Debug for SignerMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignerMaterial")
            .field("label", &self.label)
            .field("chain_len", &self.chain.len())
            .field("subject", &self.leaf().subject_display())
            .field("private_key", &"[redacted]")
            .finish()
    }
}

impl SignerMaterial {
    /// The signing (leaf) certificate.
    #[must_use]
    pub fn leaf(&self) -> &Certificate {
        &self.chain[0]
    }

    /// PEM encoding of the whole chain, leaf first (public data; safe to
    /// share as a trust anchor).
    ///
    /// # Errors
    /// Internal category when a certificate cannot be encoded.
    pub fn chain_pem(&self) -> Result<String> {
        let mut text = String::new();
        for certificate in &self.chain {
            text.push_str(
                &certificate
                    .to_pem(der::pem::LineEnding::LF)
                    .map_err(|err| {
                        MpdfuError::internal(format!("could not encode the certificate: {err}"))
                    })?,
            );
        }
        Ok(text)
    }

    /// Sign a DER blob with SHA-256 (PKCS#1 v1.5 for RSA, ECDSA for
    /// P-256) and return the raw signature bytes plus algorithm name.
    ///
    /// # Errors
    /// Internal category when the signature cannot be produced.
    pub fn sign_sha256(&self, data: &[u8]) -> Result<SignatureBytes> {
        Ok(self.private_key.sign_sha256(data))
    }

    /// Public metadata of the leaf certificate.
    #[must_use]
    pub fn info(&self) -> CertificateInfo {
        let leaf = self.leaf();
        let not_before = leaf.tbs_certificate().validity().not_before;
        let not_after = leaf.tbs_certificate().validity().not_after;
        CertificateInfo {
            label: self.label.clone(),
            subject: leaf.subject_display(),
            common_name: leaf.subject_common_name(),
            issuer: leaf.issuer_display(),
            serial_hex: hex_upper(leaf.tbs_certificate().serial_number().as_bytes()),
            not_before: cert_time_text(not_before),
            not_after: cert_time_text(not_after),
            key_algorithm: self.private_key.algorithm_name(),
            self_signed: leaf.tbs_certificate().subject() == leaf.tbs_certificate().issuer(),
            sha256_fingerprint: hex_upper(&Sha256::digest(leaf.to_der().unwrap_or_default())),
        }
    }

    /// Whether the leaf certificate is inside its validity window now.
    #[must_use]
    pub fn valid_now(&self) -> bool {
        self.leaf().valid_at(SystemTime::now())
    }

    /// PKCS#8 PEM form of the private key (for the encrypted key store).
    fn private_key_pem(&self) -> Result<zeroize::Zeroizing<String>> {
        self.private_key.to_pkcs8_pem()
    }

    /// Build a legacy PKCS#12 bundle (SHA-1/3DES key bag, RC2-40 cert bag)
    /// from this identity. Useful for round-trip tests and for exchanging
    /// an identity with tools that accept classic bundles; the password is
    /// never included in the output beyond the bundle's own protection.
    ///
    /// # Errors
    /// Usage category when the password is not UTF-8 text; internal
    /// category when the certificate or key cannot be encoded.
    pub fn to_pkcs12(&self, password: &Secret) -> Result<Vec<u8>> {
        let certificate_der = self.leaf().to_der().map_err(|err| {
            MpdfuError::internal(format!("could not encode the certificate: {err}"))
        })?;
        let key_der = self.private_key.to_pkcs8_der().map_err(|err| {
            MpdfuError::internal(format!("could not encode the private key: {err}"))
        })?;
        let password_text = std::str::from_utf8(password.expose())
            .map_err(|_| MpdfuError::usage("the PKCS#12 password must be UTF-8 text"))?;
        let pfx = p12::PFX::new(
            &certificate_der,
            key_der.as_slice(),
            None,
            password_text,
            &self.label,
        )
        .ok_or_else(|| MpdfuError::internal("could not build the PKCS#12 bundle"))?;
        Ok(pfx.to_der())
    }
}

/// Public, non-secret metadata of one stored certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateInfo {
    /// User-facing label (unique per key store).
    pub label: String,
    /// Subject distinguished name.
    pub subject: String,
    /// Subject common name.
    pub common_name: Option<String>,
    /// Issuer distinguished name.
    pub issuer: String,
    /// Serial number as upper-case hex.
    pub serial_hex: String,
    /// Validity start as `YYYY-MM-DDTHH:MM:SSZ`.
    pub not_before: String,
    /// Validity end as `YYYY-MM-DDTHH:MM:SSZ`.
    pub not_after: String,
    /// Key algorithm and size, for example `RSA-2048`.
    pub key_algorithm: String,
    /// Whether the certificate is self-signed.
    pub self_signed: bool,
    /// SHA-256 fingerprint as upper-case hex.
    pub sha256_fingerprint: String,
}

/// Payload stored (encrypted) inside one key-store entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCertificate {
    version: u32,
    info: CertificateInfo,
    chain_pem: Vec<String>,
    key_pem: String,
}

/// Protected certificate and key storage over the runtime key store.
pub struct CertificateStore {
    store: EncryptedFileKeyStore,
}

impl std::fmt::Debug for CertificateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertificateStore")
            .field("dir", &self.store.dir())
            .finish_non_exhaustive()
    }
}

impl CertificateStore {
    /// Open the store in `dir` with the user passphrase.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, passphrase: &Secret) -> Self {
        Self {
            store: EncryptedFileKeyStore::new(dir, passphrase.clone()),
        }
    }

    /// Use lighter Argon2id parameters (tests only).
    #[must_use]
    pub fn with_kdf_params(mut self, params: KdfParams) -> Self {
        self.store = self.store.with_kdf_params(params);
        self
    }

    /// Directory holding the encrypted entries.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.store.dir()
    }

    /// Save `material` under its label, replacing an entry with the same
    /// label, and return its metadata.
    ///
    /// # Errors
    /// Password category when the entry cannot be written or the key
    /// material cannot be encoded.
    pub fn save(&self, material: &SignerMaterial) -> Result<CertificateInfo> {
        let info = material.info();
        let key_pem = material.private_key_pem()?;
        let payload = StoredCertificate {
            version: STORED_CERTIFICATE_VERSION,
            info: info.clone(),
            chain_pem: material
                .chain
                .iter()
                .filter_map(|certificate| certificate.to_pem(der::pem::LineEnding::LF).ok())
                .collect(),
            key_pem: key_pem.to_string(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(|err| {
            MpdfuError::internal(format!("could not serialise the certificate entry: {err}"))
        })?;
        self.store.put(&entry_id(&info.label), &bytes)?;
        Ok(info)
    }

    /// Every stored certificate's metadata, sorted by label.
    ///
    /// # Errors
    /// Password category when the passphrase is wrong or an entry was
    /// tampered with; internal category for unreadable entries.
    pub fn list(&self) -> Result<Vec<CertificateInfo>> {
        let mut infos = Vec::new();
        let entries = match fs::read_dir(self.store.dir()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(infos),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        let mut ids: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(MpdfuError::Io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_suffix(KEY_FILE_SUFFIX) {
                ids.push(id.to_owned());
            }
        }
        ids.sort();
        for id in ids {
            let Some(bytes) = self.store.get(&id)? else {
                continue;
            };
            let payload: StoredCertificate = serde_json::from_slice(&bytes).map_err(|err| {
                MpdfuError::internal(format!("certificate entry '{id}' is corrupt: {err}"))
            })?;
            infos.push(payload.info);
        }
        infos.sort_by(|left, right| left.label.cmp(&right.label));
        Ok(infos)
    }

    /// Load the identity stored under `label`.
    ///
    /// # Errors
    /// Usage category when no entry has that label; password category
    /// for a wrong passphrase; internal category for corrupt entries.
    pub fn load(&self, label: &str) -> Result<SignerMaterial> {
        let id = self.find_id(label)?;
        let bytes = self
            .store
            .get(&id)?
            .ok_or_else(|| MpdfuError::usage(format!("no stored certificate named '{label}'")))?;
        let payload: StoredCertificate = serde_json::from_slice(&bytes).map_err(|err| {
            MpdfuError::internal(format!("certificate entry '{label}' is corrupt: {err}"))
        })?;
        let mut chain = Vec::new();
        for pem in &payload.chain_pem {
            chain.extend(parse_certificate_pem(pem)?);
        }
        if chain.is_empty() {
            return Err(MpdfuError::internal(format!(
                "certificate entry '{label}' has no certificate"
            )));
        }
        let private_key = parse_private_key_pem(&payload.key_pem, None)?;
        Ok(SignerMaterial {
            chain,
            label: payload.info.label,
            private_key,
        })
    }

    /// Delete the entry stored under `label`.
    ///
    /// # Errors
    /// Usage category when no entry has that label; password category
    /// for a wrong passphrase.
    pub fn delete(&self, label: &str) -> Result<()> {
        let id = self.find_id(label)?;
        self.store.delete(&id)
    }

    fn find_id(&self, label: &str) -> Result<String> {
        // Labels live inside the encrypted payload, so the entry id is a
        // deterministic digest of the label.
        let id = entry_id(label);
        match self.store.get(&id)? {
            Some(_) => Ok(id),
            None => Err(MpdfuError::usage(format!(
                "no stored certificate named '{label}'"
            ))),
        }
    }
}

fn entry_id(label: &str) -> String {
    let digest = Sha256::digest(label.as_bytes());
    format!("cert-{}", hex_lower(&digest[..16]))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02X}");
    }
    out
}

/// Load an identity from a PKCS#12 bundle.
///
/// Supports the PKCS#12 PBE schemes implemented by the pure-Rust `p12`
/// parser (SHA-1/3DES and SHA-1/RC2-40, the classic bundles most tools
/// emit, for example with an OpenSSL `-legacy` export). Bundles using
/// PBES2/AES or a non-SHA-1 MAC are rejected with a clear unsupported
/// message instead of a misleading password error.
///
/// # Errors
/// Input-unavailable category for a missing file; password category for
/// a wrong password; unsupported category for a malformed bundle or an
/// unsupported encryption scheme.
pub fn load_pkcs12(path: &Path, password: &Secret, label: Option<&str>) -> Result<SignerMaterial> {
    let bytes = fs::read(path).map_err(|err| MpdfuError::input_io(path, &err))?;
    let pfx = p12::PFX::parse(&bytes).map_err(|_| {
        MpdfuError::unsupported(format!(
            "'{}' is not a readable PKCS#12 bundle",
            path.display()
        ))
    })?;
    let password_text = std::str::from_utf8(password.expose())
        .map_err(|_| MpdfuError::usage("the PKCS#12 password must be UTF-8 text"))?;
    // Only check the MAC when the parser understands its digest; an
    // unsupported MAC must not turn a right password into a false
    // negative (or trip the parser's debug assertion).
    if let Some(mac) = &pfx.mac_data {
        if mac.mac.digest_algorithm == p12::AlgorithmIdentifier::Sha1
            && !pfx.verify_mac(password_text)
        {
            return Err(MpdfuError::password_incorrect(Some(path.to_path_buf())));
        }
    }
    let bags = collect_bags(&pfx, password_text, path)?;
    let mut certificates = Vec::new();
    let mut key_der: Option<Vec<u8>> = None;
    let mut friendly_name: Option<String> = None;
    for bag in &bags {
        if friendly_name.is_none() {
            friendly_name = bag.friendly_name();
        }
        if let Some(cert) = bag.bag.get_x509_cert() {
            certificates.push(cert);
        }
        if key_der.is_none() {
            if let Some(key) = key_from_bag(&bag.bag, password_text, path)? {
                key_der = Some(key);
            }
        }
    }
    let key_der = key_der.ok_or_else(|| {
        MpdfuError::unsupported(format!(
            "'{}' contains no private key (or its key bag uses an unsupported encryption)",
            path.display()
        ))
    })?;
    let private_key = parse_private_key_der(&key_der, Some(password))?;
    let mut chain: Vec<Certificate> = certificates
        .iter()
        .filter_map(|der| Certificate::from_der(der).ok())
        .collect();
    order_chain(&mut chain, &private_key)?;
    if chain.is_empty() {
        return Err(MpdfuError::unsupported(format!(
            "'{}' contains no certificate",
            path.display()
        )));
    }
    let label = label
        .map(str::to_owned)
        .or(friendly_name)
        .unwrap_or_else(|| {
            path.file_stem().map_or_else(
                || "imported".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            )
        });
    Ok(SignerMaterial {
        chain,
        label,
        private_key,
    })
}

/// Load an identity from a PEM certificate plus private key.
///
/// The certificate file may contain the whole chain; the leaf is found
/// by matching the private key's public key. `key_password` decrypts an
/// `ENCRYPTED PRIVATE KEY` block. `key_password` is never echoed.
///
/// # Errors
/// Input-unavailable category for missing files; password category for a
/// wrong key password; unsupported category for unreadable PEM.
pub fn load_pem(
    certificate_path: &Path,
    key_path: &Path,
    key_password: Option<&Secret>,
    label: Option<&str>,
) -> Result<SignerMaterial> {
    let certificate_text = fs::read_to_string(certificate_path)
        .map_err(|err| MpdfuError::input_io(certificate_path, &err))?;
    let key_text =
        fs::read_to_string(key_path).map_err(|err| MpdfuError::input_io(key_path, &err))?;
    let mut chain = parse_certificate_pem(&certificate_text)?;
    if chain.is_empty() {
        return Err(MpdfuError::unsupported(format!(
            "'{}' contains no certificate",
            certificate_path.display()
        )));
    }
    let private_key = parse_private_key_pem(&key_text, key_password)?;
    order_chain(&mut chain, &private_key)?;
    let label = label.map_or_else(
        || {
            certificate_path.file_stem().map_or_else(
                || "imported".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            )
        },
        str::to_owned,
    );
    Ok(SignerMaterial {
        chain,
        label,
        private_key,
    })
}

/// Generate a self-signed signing certificate.
///
/// Defaults: RSA-2048 (or ECDSA P-256), 365 days of validity, and a
/// label equal to the common name. Extensions follow the end-entity
/// profile: basic constraints CA=false, digital signature and
/// non-repudiation key usage, subject/authority key identifiers.
///
/// # Errors
/// Usage category for an empty common name or out-of-range validity;
/// internal category when the system random source or key generation
/// End-entity signing profile: no CA powers, digital signature and
/// non-repudiation key usage, plus subject/authority key identifiers.
struct SigningProfile {
    subject: Name,
    issuer: Name,
}

impl Profile for SigningProfile {
    fn get_issuer(&self, _subject: &Name) -> Name {
        self.issuer.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    #[allow(clippy::vec_init_then_push)] // Each extension needs the ones already built.
    fn build_extensions(
        &self,
        spk: spki::SubjectPublicKeyInfoRef<'_>,
        _issuer_spk: spki::SubjectPublicKeyInfoRef<'_>,
        tbs: &x509_cert::certificate::TbsCertificate,
    ) -> std::result::Result<Vec<x509_cert::ext::Extension>, x509_cert::builder::Error> {
        let ski = SubjectKeyIdentifier::try_from(spk)?;
        let mut extensions = Vec::with_capacity(4);
        extensions.push(
            AuthorityKeyIdentifier {
                key_identifier: Some(ski.0.clone()),
                ..Default::default()
            }
            .to_extension(tbs.subject(), &extensions)?,
        );
        extensions.push(
            BasicConstraints {
                ca: false,
                path_len_constraint: None,
            }
            .to_extension(tbs.subject(), &extensions)?,
        );
        extensions.push(
            KeyUsage(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation)
                .to_extension(tbs.subject(), &extensions)?,
        );
        extensions.push(ski.to_extension(tbs.subject(), &extensions)?);
        Ok(extensions)
    }
}

/// fails.
///
/// # Errors
/// Usage category for an empty subject or an invalid validity period;
/// internal category for key generation, certificate encoding, or time
/// conversion failures.
pub fn generate_self_signed(options: &SelfSignedOptions) -> Result<SignerMaterial> {
    if options.subject.common_name.trim().is_empty() {
        return Err(MpdfuError::usage(
            "a generated certificate needs a non-empty common name",
        ));
    }
    if options.validity_days == 0 || options.validity_days > 3650 {
        return Err(MpdfuError::usage(
            "certificate validity must be between 1 and 3650 days",
        ));
    }
    let subject = name_from_subject(&options.subject)?;
    let validity = Validity::from_now(Duration::from_secs(
        u64::from(options.validity_days) * 86_400,
    ))
    .map_err(|err| MpdfuError::internal(format!("could not compute validity: {err}")))?;
    let mut serial_bytes = [0_u8; 16];
    let mut rng = rng();
    rng.fill::<u8>(&mut serial_bytes);
    // Keep the serial positive (clear the sign bit).
    serial_bytes[0] &= 0x7f;
    if serial_bytes[0] == 0 {
        serial_bytes[0] = 1;
    }
    let serial = SerialNumber::new(&serial_bytes)
        .map_err(|err| MpdfuError::internal(format!("could not build a serial number: {err}")))?;

    let (chain, private_key) = match options.algorithm {
        KeyAlgorithm::Rsa => {
            let bits = options.rsa_bits.clamp(2048, 4096);
            let key = RsaPrivateKey::new(&mut rng, bits).map_err(|err| {
                MpdfuError::internal(format!("could not generate an RSA key: {err}"))
            })?;
            let signer = RsaSigningKey::<sha2::Sha256>::new(key.clone());
            let spki =
                SubjectPublicKeyInfoOwned::from_key(&signer.verifying_key()).map_err(|err| {
                    MpdfuError::internal(format!("could not encode the public key: {err}"))
                })?;
            let profile = SigningProfile {
                subject: subject.clone(),
                issuer: subject.clone(),
            };
            let builder = CertificateBuilder::new(profile, serial, validity, spki)
                .map_err(|err| builder_error(&err))?;
            let certificate = builder
                .build::<_, RsaSignature>(&signer)
                .map_err(|err| builder_error(&err))?;
            (vec![certificate], PrivateKeyMaterial::Rsa(key))
        }
        KeyAlgorithm::EcdsaP256 => {
            let key = P256SigningKey::generate_from_rng(&mut rng);
            let spki = SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).map_err(|err| {
                MpdfuError::internal(format!("could not encode the public key: {err}"))
            })?;
            let profile = SigningProfile {
                subject: subject.clone(),
                issuer: subject.clone(),
            };
            let builder = CertificateBuilder::new(profile, serial, validity, spki)
                .map_err(|err| builder_error(&err))?;
            let certificate = builder
                .build::<_, p256::ecdsa::DerSignature>(&key)
                .map_err(|err| builder_error(&err))?;
            (vec![certificate], PrivateKeyMaterial::EcdsaP256(key))
        }
    };
    let label = options
        .label
        .clone()
        .unwrap_or_else(|| options.subject.common_name.clone());
    Ok(SignerMaterial {
        chain,
        label,
        private_key,
    })
}

fn builder_error(err: &x509_cert::builder::Error) -> MpdfuError {
    MpdfuError::internal(format!("could not build the certificate: {err}"))
}

fn name_from_subject(subject: &CertificateSubject) -> Result<Name> {
    let mut rdns = Vec::new();
    let mut push = |oid: der::asn1::ObjectIdentifier, value: &str| -> Result<()> {
        let value = Any::new(
            der::Tag::Utf8String,
            Utf8StringRef::new(value)
                .map_err(|err| MpdfuError::usage(format!("invalid subject value: {err}")))?
                .as_bytes()
                .to_vec(),
        )
        .map_err(|err| MpdfuError::internal(format!("could not encode a subject value: {err}")))?;
        let atv = AttributeTypeAndValue { oid, value };
        let rdn = RelativeDistinguishedName::try_from(vec![atv])
            .map_err(|err| MpdfuError::internal(format!("could not build a name: {err}")))?;
        rdns.push(rdn);
        Ok(())
    };
    if let Some(country) = &subject.country {
        push(oids::COUNTRY, country)?;
    }
    if let Some(state) = &subject.state {
        push(oids::STATE, state)?;
    }
    if let Some(locality) = &subject.locality {
        push(oids::LOCALITY, locality)?;
    }
    if let Some(organization) = &subject.organization {
        push(oids::ORGANIZATION, organization)?;
    }
    if let Some(unit) = &subject.organizational_unit {
        push(oids::ORGANIZATIONAL_UNIT, unit)?;
    }
    push(oids::COMMON_NAME, subject.common_name.trim())?;
    if let Some(email) = &subject.email {
        push(oids::EMAIL, email)?;
    }
    let mut sequence = RdnSequence::default();
    for rdn in rdns {
        sequence.push(rdn);
    }
    Ok(Name::hazmat_from_rdn_sequence(sequence))
}

/// PKCS#12 password encoding: `BMPString` (UTF-16BE) plus a NUL terminator.
fn bmp_password(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

fn is_pbes2(oid: &yasna::models::ObjectIdentifier) -> bool {
    *oid == yasna::models::ObjectIdentifier::from_slice(&[1, 2, 840, 113_549, 1, 5, 13])
}

/// Decrypt one PBES2 payload (AES-CBC + PBKDF2) with the UTF-8 password.
fn decrypt_pbes2(
    parameters: &[u8],
    ciphertext: &[u8],
    password: &str,
    path: &Path,
) -> Result<Vec<u8>> {
    let parameters = pkcs5::pbes2::Parameters::from_der(parameters).map_err(|err| {
        MpdfuError::unsupported(format!(
            "'{}' uses PBES2 parameters this build cannot read: {err}",
            path.display()
        ))
    })?;
    parameters
        .decrypt(password.as_bytes(), ciphertext)
        .map_err(|_| MpdfuError::password_incorrect(Some(path.to_path_buf())))
}

/// Decrypt the payload of one `EncryptedData` content info, handling both
/// the classic PKCS#12 PBE schemes and PBES2.
fn decrypt_encrypted_content(
    info: &p12::EncryptedContentInfo,
    password: &str,
    path: &Path,
) -> Result<Option<Vec<u8>>> {
    match &info.content_encryption_algorithm {
        p12::AlgorithmIdentifier::OtherAlg(other) if is_pbes2(&other.algorithm_type) => {
            let parameters = other.params.as_deref().ok_or_else(|| {
                MpdfuError::unsupported("the PKCS#12 bundle has PBES2 without parameters")
            })?;
            let plaintext = decrypt_pbes2(parameters, &info.encrypted_content, password, path)?;
            Ok(Some(plaintext))
        }
        algorithm => Ok(algorithm.decrypt_pbe(&info.encrypted_content, &bmp_password(password))),
    }
}

/// Extract every safe bag, decrypting modern PBES2 bundles that the
/// underlying parser leaves encrypted.
fn collect_bags(pfx: &p12::PFX, password: &str, path: &Path) -> Result<Vec<p12::SafeBag>> {
    let bmp = bmp_password(password);
    let data = pfx
        .auth_safe
        .data(&bmp)
        .ok_or_else(|| MpdfuError::password_incorrect(Some(path.to_path_buf())))?;
    let contents = yasna::parse_der(&data, |reader| {
        reader.collect_sequence_of(p12::ContentInfo::parse)
    })
    .map_err(|err| {
        MpdfuError::unsupported(format!(
            "'{}' is not a readable PKCS#12 bundle: {err}",
            path.display()
        ))
    })?;
    let mut bags = Vec::new();
    for content in &contents {
        let decrypted = match content {
            p12::ContentInfo::EncryptedData(encrypted) => {
                decrypt_encrypted_content(&encrypted.encrypted_content_info, password, path)?
            }
            other => other.data(&bmp),
        };
        let decrypted =
            decrypted.ok_or_else(|| MpdfuError::password_incorrect(Some(path.to_path_buf())))?;
        let parsed = yasna::parse_der(&decrypted, |reader| {
            reader.collect_sequence_of(p12::SafeBag::parse)
        })
        .map_err(|err| {
            MpdfuError::unsupported(format!(
                "'{}' contains unreadable PKCS#12 bags: {err}",
                path.display()
            ))
        })?;
        bags.extend(parsed);
    }
    Ok(bags)
}

/// Decrypt one key bag (classic PBE or PBES2).
fn key_from_bag(bag: &p12::SafeBagKind, password: &str, path: &Path) -> Result<Option<Vec<u8>>> {
    if let p12::SafeBagKind::Pkcs8ShroudedKeyBag(info) = bag {
        return match &info.encryption_algorithm {
            p12::AlgorithmIdentifier::OtherAlg(other) if is_pbes2(&other.algorithm_type) => {
                let parameters = other.params.as_deref().ok_or_else(|| {
                    MpdfuError::unsupported("the PKCS#12 key bag has PBES2 without parameters")
                })?;
                let plaintext = decrypt_pbes2(parameters, &info.encrypted_data, password, path)?;
                Ok(Some(plaintext))
            }
            algorithm => Ok(algorithm.decrypt_pbe(&info.encrypted_data, &bmp_password(password))),
        };
    }
    Ok(bag.get_key(&bmp_password(password)))
}

/// Parse every `CERTIFICATE` PEM block in `text`.
///
/// # Errors
/// Unsupported category when a block is not a valid certificate.
pub fn parse_certificate_pem(text: &str) -> Result<Vec<Certificate>> {
    let mut certificates = Vec::new();
    for block in pem_blocks(text, "CERTIFICATE") {
        let certificate = Certificate::from_pem(block.as_bytes())
            .map_err(|err| MpdfuError::unsupported(format!("invalid PEM certificate: {err}")))?;
        certificates.push(certificate);
    }
    Ok(certificates)
}

/// Extract every PEM block with `label` from `text`.
fn pem_blocks(text: &str, label: &str) -> Vec<String> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&begin) {
        let after = &rest[start..];
        let Some(stop) = after.find(&end) else {
            break;
        };
        blocks.push(after[..stop + end.len()].to_owned());
        rest = &after[stop + end.len()..];
    }
    blocks
}

fn first_pem_label(text: &str) -> Option<String> {
    for label in [
        "ENCRYPTED PRIVATE KEY",
        "PRIVATE KEY",
        "RSA PRIVATE KEY",
        "EC PRIVATE KEY",
    ] {
        if text.contains(&format!("-----BEGIN {label}-----")) {
            return Some(label.to_owned());
        }
    }
    None
}

fn parse_private_key_pem(text: &str, password: Option<&Secret>) -> Result<PrivateKeyMaterial> {
    let label = first_pem_label(text).ok_or_else(|| {
        MpdfuError::unsupported("no private key PEM block found (expected PRIVATE KEY, RSA PRIVATE KEY, EC PRIVATE KEY, or ENCRYPTED PRIVATE KEY)")
    })?;
    let block = pem_blocks(text, &label)
        .into_iter()
        .next()
        .ok_or_else(|| MpdfuError::unsupported("the private key PEM block is incomplete"))?;
    if label == "ENCRYPTED PRIVATE KEY" {
        let password = password.ok_or_else(|| MpdfuError::password_required(None))?;
        let der = der_from_pem(&block).map_err(|err| {
            MpdfuError::unsupported(format!("invalid encrypted private key: {err}"))
        })?;
        let info = pkcs8::EncryptedPrivateKeyInfoRef::try_from(der.as_slice()).map_err(|err| {
            MpdfuError::unsupported(format!("invalid encrypted private key: {err}"))
        })?;
        let password_text = std::str::from_utf8(password.expose())
            .map_err(|_| MpdfuError::usage("the key password must be UTF-8 text"))?;
        let document = info
            .decrypt(password_text)
            .map_err(|_| MpdfuError::password_incorrect(None))?;
        return parse_private_key_der(document.as_bytes(), Some(password));
    }
    if label == "RSA PRIVATE KEY" {
        let key = RsaPrivateKey::from_pkcs1_pem(&block)
            .map_err(|err| MpdfuError::unsupported(format!("invalid RSA private key: {err}")))?;
        return Ok(PrivateKeyMaterial::Rsa(key));
    }
    if label == "EC PRIVATE KEY" {
        let secret = p256::SecretKey::from_sec1_pem(&block)
            .map_err(|err| MpdfuError::unsupported(format!("invalid EC private key: {err}")))?;
        return Ok(PrivateKeyMaterial::EcdsaP256(secret.into()));
    }
    parse_private_key_der(
        &der_from_pem(&block)
            .map_err(|err| MpdfuError::unsupported(format!("invalid private key PEM: {err}")))?,
        password,
    )
}

fn der_from_pem(block: &str) -> std::result::Result<Vec<u8>, der::Error> {
    pem_rfc7468::decode_vec(block.as_bytes())
        .map(|(_, der)| der)
        .map_err(|_| der::Error::from(der::ErrorKind::Failed))
}

fn parse_private_key_der(der: &[u8], password: Option<&Secret>) -> Result<PrivateKeyMaterial> {
    // PKCS#8 PrivateKeyInfo, or an encrypted PKCS#8 container.
    if let Ok(info) = pkcs8::PrivateKeyInfoRef::try_from(der) {
        let algorithm = info.algorithm.oid;
        if algorithm == rsa_encryption_oid() {
            let key = RsaPrivateKey::from_pkcs8_der(der).map_err(|err| {
                MpdfuError::unsupported(format!("invalid RSA private key: {err}"))
            })?;
            return Ok(PrivateKeyMaterial::Rsa(key));
        }
        if algorithm == ec_public_key_oid() {
            let key = P256SigningKey::from_pkcs8_der(der)
                .map_err(|err| MpdfuError::unsupported(format!("invalid EC private key: {err}")))?;
            return Ok(PrivateKeyMaterial::EcdsaP256(key));
        }
        return Err(MpdfuError::unsupported(format!(
            "unsupported private-key algorithm {algorithm}"
        )));
    }
    // EncryptedPrivateKeyInfo
    if let Ok(info) = pkcs8::EncryptedPrivateKeyInfoRef::try_from(der) {
        let password = password.ok_or_else(|| MpdfuError::password_required(None))?;
        let password_text = std::str::from_utf8(password.expose())
            .map_err(|_| MpdfuError::usage("the key password must be UTF-8 text"))?;
        let document = info
            .decrypt(password_text)
            .map_err(|_| MpdfuError::password_incorrect(None))?;
        return parse_private_key_der(document.as_bytes(), Some(password));
    }
    // Bare PKCS#1 RSA key.
    if let Ok(key) = RsaPrivateKey::from_pkcs1_der(der) {
        return Ok(PrivateKeyMaterial::Rsa(key));
    }
    Err(MpdfuError::unsupported(
        "the private key is not PKCS#8, encrypted PKCS#8, or PKCS#1 RSA",
    ))
}

fn rsa_encryption_oid() -> der::asn1::ObjectIdentifier {
    der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1")
}

fn ec_public_key_oid() -> der::asn1::ObjectIdentifier {
    der::asn1::ObjectIdentifier::new_unwrap("1.2.840.10045.2.1")
}

/// Put the certificate matching the private key first, then the rest in
/// issuer order (best effort; unreadable links keep their input order).
fn order_chain(chain: &mut Vec<Certificate>, key: &PrivateKeyMaterial) -> Result<()> {
    let spki = key.public_spki_der()?;
    let leaf = chain
        .iter()
        .position(|certificate| {
            certificate
                .tbs_certificate()
                .subject_public_key_info()
                .to_der()
                .is_ok_and(|der| der == spki)
        })
        .or_else(|| {
            chain.iter().position(|certificate| {
                !certificate
                    .tbs_certificate()
                    .extensions()
                    .as_ref()
                    .is_some_and(|extensions| {
                        extensions.iter().any(|extension| {
                            extension.extn_id
                                == der::asn1::ObjectIdentifier::new_unwrap("2.5.29.19")
                        })
                    })
            })
        })
        .unwrap_or(0);
    let leaf = chain.remove(leaf);
    let mut ordered = vec![leaf];
    while !chain.is_empty() {
        let issuer = ordered
            .last()
            .map(|certificate: &Certificate| certificate.tbs_certificate().issuer().clone());
        let position = issuer
            .and_then(|issuer| {
                chain
                    .iter()
                    .position(|candidate| candidate.tbs_certificate().subject() == &issuer)
            })
            .unwrap_or(0);
        ordered.push(chain.remove(position));
    }
    *chain = ordered;
    Ok(())
}

/// Verify a certificate's signature against its issuer's public key.
///
/// Supports RSA PKCS#1 v1.5 (SHA-256/384/512) and ECDSA P-256; other
/// algorithms report `false` rather than guessing.
#[must_use]
pub fn certificate_signed_by(child: &Certificate, issuer: &Certificate) -> bool {
    let Ok(tbs) = child.tbs_certificate().to_der() else {
        return false;
    };
    let algorithm = child.signature_algorithm().oid;
    let signature = child.signature().raw_bytes();
    let spki = &issuer.tbs_certificate().subject_public_key_info();
    if algorithm == rsa_encryption_oid()
        || algorithm == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11")
        || algorithm == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12")
        || algorithm == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13")
    {
        let digest = if algorithm
            == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11")
        {
            DigestAlgorithm::Sha256
        } else if algorithm == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12") {
            DigestAlgorithm::Sha384
        } else if algorithm == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13") {
            DigestAlgorithm::Sha512
        } else {
            DigestAlgorithm::Sha256
        };
        return verify_public_key(spki, digest, &tbs, signature).unwrap_or(false);
    }
    if algorithm == der::asn1::ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2")
        || algorithm == ec_public_key_oid()
    {
        return verify_public_key(spki, DigestAlgorithm::Sha256, &tbs, signature).unwrap_or(false);
    }
    false
}

/// Verify `signature` over `data` with the public key in `spki`.
///
/// Supports RSA PKCS#1 v1.5 and ECDSA P-256. The signature for ECDSA is
/// the DER `Ecdsa-Sig-Value`; `data` is hashed with `digest` in both cases.
///
/// # Errors
/// Unsupported category for an unsupported key algorithm or malformed
/// public key.
pub fn verify_public_key(
    spki: &SubjectPublicKeyInfoOwned,
    digest: DigestAlgorithm,
    data: &[u8],
    signature: &[u8],
) -> Result<bool> {
    let algorithm = spki.algorithm.oid;
    if algorithm == rsa_encryption_oid() || algorithm == rsa_pss_oid() {
        let spki_der = spki
            .to_der()
            .map_err(|err| MpdfuError::unsupported(format!("invalid public key: {err}")))?;
        let key = RsaPublicKey::from_public_key_der(&spki_der)
            .map_err(|err| MpdfuError::unsupported(format!("invalid RSA public key: {err}")))?;
        let (hashed, scheme) = match digest {
            DigestAlgorithm::Sha256 => (
                Sha256::digest(data).to_vec(),
                Pkcs1v15Sign::new::<sha2::Sha256>(),
            ),
            DigestAlgorithm::Sha384 => (
                Sha384::digest(data).to_vec(),
                Pkcs1v15Sign::new::<sha2::Sha384>(),
            ),
            DigestAlgorithm::Sha512 => (
                Sha512::digest(data).to_vec(),
                Pkcs1v15Sign::new::<sha2::Sha512>(),
            ),
        };
        Ok(key.verify(scheme, &hashed, signature).is_ok())
    } else if algorithm == ec_public_key_oid() {
        let spki_der = spki
            .to_der()
            .map_err(|err| MpdfuError::unsupported(format!("invalid public key: {err}")))?;
        let key = P256VerifyingKey::from_public_key_der(&spki_der)
            .map_err(|err| MpdfuError::unsupported(format!("invalid EC public key: {err}")))?;
        let signature = P256Signature::from_der(signature)
            .map_err(|err| MpdfuError::unsupported(format!("invalid ECDSA signature: {err}")))?;
        Ok(key.verify_prehash(&digest.hash(data), &signature).is_ok())
    } else {
        Err(MpdfuError::unsupported(format!(
            "unsupported public-key algorithm {algorithm}"
        )))
    }
}

fn rsa_pss_oid() -> der::asn1::ObjectIdentifier {
    der::asn1::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10")
}

pub(crate) fn cert_time_text(time: x509_cert::time::Time) -> String {
    let date = time.to_date_time();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        date.year(),
        date.month(),
        date.day(),
        date.hour(),
        date.minutes(),
        date.seconds()
    )
}

/// Load trust anchors from PEM files or directories of PEM/CRT files.
///
/// # Errors
/// Input-unavailable category for unreadable paths; unsupported category
/// when a file contains no certificate.
pub fn load_trust_anchors(paths: &[PathBuf]) -> Result<Vec<Certificate>> {
    let mut anchors = Vec::new();
    for path in paths {
        let mut files = Vec::new();
        if path.is_dir() {
            let entries = fs::read_dir(path).map_err(|err| MpdfuError::input_io(path, &err))?;
            for entry in entries {
                let entry = entry.map_err(MpdfuError::Io)?;
                let candidate = entry.path();
                if candidate.is_file() {
                    files.push(candidate);
                }
            }
            files.sort();
        } else {
            files.push(path.clone());
        }
        for file in files {
            let bytes = fs::read(&file).map_err(|err| MpdfuError::input_io(&file, &err))?;
            if let Ok(text) = std::str::from_utf8(&bytes) {
                let certificates = parse_certificate_pem(text)?;
                if certificates.is_empty() {
                    // A DER certificate is also accepted.
                    if let Ok(certificate) = Certificate::from_der(&bytes) {
                        anchors.push(certificate);
                        continue;
                    }
                    return Err(MpdfuError::unsupported(format!(
                        "'{}' contains no certificate",
                        file.display()
                    )));
                }
                anchors.extend(certificates);
            } else if let Ok(certificate) = Certificate::from_der(&bytes) {
                anchors.push(certificate);
            } else {
                return Err(MpdfuError::unsupported(format!(
                    "'{}' is not a PEM or DER certificate",
                    file.display()
                )));
            }
        }
    }
    Ok(anchors)
}

/// Local revocation data: serial numbers or SHA-256 fingerprints.
#[derive(Debug, Clone, Default)]
pub struct RevocationList {
    serials: HashSet<String>,
    fingerprints: HashSet<String>,
}

impl RevocationList {
    /// Load a JSON revocation file: either an array of hex strings or an
    /// object `{"revoked": ["..."]}`. Each string is matched
    /// case-insensitively against the certificate serial or its SHA-256
    /// fingerprint.
    ///
    /// # Errors
    /// Input-unavailable category for a missing file; unsupported
    /// category for invalid JSON.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let text = fs::read_to_string(path).map_err(|err| MpdfuError::input_io(path, &err))?;
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|err| {
            MpdfuError::unsupported(format!(
                "revocation file '{}' is not valid JSON: {err}",
                path.display()
            ))
        })?;
        let items = match &value {
            serde_json::Value::Array(items) => items.clone(),
            serde_json::Value::Object(map) => map
                .get("revoked")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut list = Self::default();
        for item in items {
            let Some(text) = item.as_str() else { continue };
            let text = text.trim();
            if text.len() == 64 {
                list.fingerprints.insert(text.to_uppercase());
            } else {
                list.serials.insert(text.to_uppercase());
            }
        }
        Ok(list)
    }

    /// Whether a certificate is listed as revoked.
    #[must_use]
    pub fn is_revoked(&self, info: &CertificateInfo) -> bool {
        self.serials.contains(&info.serial_hex)
            || self.fingerprints.contains(&info.sha256_fingerprint)
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.serials.len() + self.fingerprints.len()
    }

    /// Whether the list has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Certificate helper extensions used by the signing reports.
pub trait CertificateExt {
    /// `CN=..., O=..., C=...` display form.
    fn subject_display(&self) -> String;
    /// Issuer display form.
    fn issuer_display(&self) -> String;
    /// Common name of the subject.
    fn subject_common_name(&self) -> Option<String>;
    /// Whether `now` falls inside the validity window.
    fn valid_at(&self, now: SystemTime) -> bool;
}

impl CertificateExt for Certificate {
    fn subject_display(&self) -> String {
        name_display(self.tbs_certificate().subject())
    }

    fn issuer_display(&self) -> String {
        name_display(self.tbs_certificate().issuer())
    }

    fn subject_common_name(&self) -> Option<String> {
        name_attribute(self.tbs_certificate().subject(), oids::COMMON_NAME)
    }

    fn valid_at(&self, now: SystemTime) -> bool {
        let Ok(now) = now.duration_since(UNIX_EPOCH) else {
            return false;
        };
        let not_before = self
            .tbs_certificate()
            .validity()
            .not_before
            .to_unix_duration();
        let not_after = self
            .tbs_certificate()
            .validity()
            .not_after
            .to_unix_duration();
        now >= not_before && now <= not_after
    }
}

fn name_display(name: &Name) -> String {
    let mut parts = Vec::new();
    for rdn in name.iter_rdn() {
        for atv in rdn.iter() {
            let label = match atv.oid.as_bytes() {
                bytes if bytes == oids::COMMON_NAME.as_bytes() => "CN",
                bytes if bytes == oids::ORGANIZATION.as_bytes() => "O",
                bytes if bytes == oids::ORGANIZATIONAL_UNIT.as_bytes() => "OU",
                bytes if bytes == oids::COUNTRY.as_bytes() => "C",
                bytes if bytes == oids::STATE.as_bytes() => "ST",
                bytes if bytes == oids::LOCALITY.as_bytes() => "L",
                bytes if bytes == oids::EMAIL.as_bytes() => "emailAddress",
                _ => continue,
            };
            let value = String::from_utf8_lossy(atv.value.value()).into_owned();
            parts.push(format!("{label}={value}"));
        }
    }
    parts.join(", ")
}

fn name_attribute(name: &Name, oid: der::asn1::ObjectIdentifier) -> Option<String> {
    for rdn in name.iter_rdn() {
        for atv in rdn.iter() {
            if atv.oid.as_bytes() == oid.as_bytes() {
                return Some(String::from_utf8_lossy(atv.value.value()).into_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        CertificateSubject, DigestAlgorithm, KeyAlgorithm, SelfSignedOptions,
        certificate_signed_by, generate_self_signed, hex_upper,
    };
    use sha2::{Digest, Sha256};

    #[test]
    fn generated_rsa_and_ecdsa_certificates_are_self_signed()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        for algorithm in [KeyAlgorithm::Rsa, KeyAlgorithm::EcdsaP256] {
            let options = SelfSignedOptions {
                subject: CertificateSubject {
                    common_name: "Signer".to_owned(),
                    organization: Some("Example".to_owned()),
                    country: Some("US".to_owned()),
                    ..CertificateSubject::default()
                },
                validity_days: 30,
                algorithm,
                rsa_bits: 2048,
                label: None,
            };
            let material = generate_self_signed(&options)?;
            let leaf = material.leaf();
            assert_eq!(
                leaf.tbs_certificate().subject(),
                leaf.tbs_certificate().issuer()
            );
            assert!(certificate_signed_by(leaf, leaf), "{algorithm:?}");
            let info = material.info();
            assert!(info.subject.contains("CN=Signer"));
            assert!(info.self_signed);
            assert_eq!(info.sha256_fingerprint.len(), 64);
            assert!(material.valid_now());
        }
        Ok(())
    }

    #[test]
    fn digest_algorithms_roundtrip_their_oids() {
        for digest in [
            DigestAlgorithm::Sha256,
            DigestAlgorithm::Sha384,
            DigestAlgorithm::Sha512,
        ] {
            assert_eq!(DigestAlgorithm::from_oid(digest.oid()), Some(digest));
            assert_eq!(digest.hash(b"data").len(), digest.hash(b"data").len());
        }
        assert_ne!(
            DigestAlgorithm::Sha256.hash(b"a"),
            DigestAlgorithm::Sha256.hash(b"b")
        );
        assert_eq!(hex_upper(&Sha256::digest(b"")[..4]), "E3B0C442");
    }
}
