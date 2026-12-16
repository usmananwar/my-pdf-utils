//! Signing, verification, and clearing requests shared by the CLI and the
//! GUI, plus the certificate-handling helpers both frontends use.
//!
//! The flow is the same in both frontends: a [`SigningRequest`] carries
//! paths and (redacted) secrets, [`execute_signing_request`] opens the
//! document through the engine, resolves a certificate identity (import,
//! key store, or generation), builds the PAdES Baseline B CMS container,
//! and returns one [`CommandOutcome`] with the human report and the
//! structured JSON result. Verification returns the same vocabulary in
//! both frontends ([`SignatureReport`]), and a completed negative
//! verification is the runtime `verification-negative` error (exit `1`).
//!
//! Nothing in this module uses the network: trust anchors and revocation
//! data are local files, and the signing time comes from the local clock.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use der::Encode;
use mpdfu_engine::{
    ClearReport, Document, PageBox, PdfEngine, SignatureAppearance, SignatureEntry,
    SignatureSelection, SignatureSpec,
};
use mpdfu_runtime::command::{CommandOutcome, OperationContext};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::logging::{Event, Outcome};
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{MpdfuError, Result};
use serde::Serialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, UtcOffset};

use crate::certificate::{
    CertificateExt, CertificateInfo, CertificateStore, CertificateSubject, KeyAlgorithm,
    RevocationList, SelfSignedOptions, SignerMaterial, certificate_signed_by, generate_self_signed,
    load_pem, load_pkcs12, load_trust_anchors,
};
use crate::cms::{build_detached_cms, verify_detached_cms};
use crate::encryption::{NoopObserver, SecurityProgressObserver};

/// Integrity status: the signature and digest are cryptographically valid.
pub const INTEGRITY_VALID: &str = "valid";
/// Integrity status: the signature or digest does not match the bytes.
pub const INTEGRITY_INVALID: &str = "invalid";

/// Trust status: a chain to a local trust anchor was verified.
pub const TRUST_TRUSTED: &str = "trusted";
/// Trust status: no chain to a local trust anchor.
pub const TRUST_UNTRUSTED: &str = "untrusted";

/// Certificate status: inside the validity window.
pub const CERT_VALID: &str = "certificate-valid";
/// Certificate status: past `notAfter`.
pub const CERT_EXPIRED: &str = "certificate-expired";
/// Certificate status: before `notBefore`.
pub const CERT_NOT_YET_VALID: &str = "certificate-not-yet-valid";
/// Certificate status: listed in the local revocation data.
pub const CERT_REVOKED: &str = "certificate-revoked";
/// Certificate status: unreadable or unsupported.
pub const CERT_UNKNOWN: &str = "certificate-unknown";

/// Modification status: the signed revision is the last revision.
pub const MODIFICATION_INTACT: &str = "intact";
/// Modification status: later revisions are themselves signed.
pub const MODIFICATION_UPDATED: &str = "updated-after-signing";
/// Modification status: later bytes are not covered by another signature.
pub const MODIFICATION_MODIFIED: &str = "modified-after-signing";

/// Where a certificate identity comes from.
#[derive(Debug, Clone)]
pub struct KeyStoreTarget {
    /// Key store directory.
    pub dir: PathBuf,
    /// Key store passphrase.
    pub passphrase: Secret,
}

/// Certificate source for a signing request.
#[derive(Debug, Clone)]
pub enum SigningCredential {
    /// PKCS#12 bundle, optionally stored in the key store first.
    Pkcs12 {
        /// Bundle path.
        path: PathBuf,
        /// Bundle password.
        password: Secret,
        /// Label override.
        label: Option<String>,
        /// Key store to import into before signing.
        store: Option<KeyStoreTarget>,
    },
    /// PEM certificate and private key, optionally stored first.
    Pem {
        /// Certificate (chain) path.
        certificate: PathBuf,
        /// Private key path.
        key: PathBuf,
        /// Password for an encrypted PKCS#8 key.
        key_password: Option<Secret>,
        /// Label override.
        label: Option<String>,
        /// Key store to import into before signing.
        store: Option<KeyStoreTarget>,
    },
    /// Use a certificate already in the protected key store.
    KeyStore {
        /// Key store directory.
        dir: PathBuf,
        /// Key store passphrase.
        passphrase: Secret,
        /// Stored certificate label.
        label: String,
    },
    /// Generate a self-signed certificate, store it, and use it.
    GenerateSelfSigned {
        /// Key store directory.
        dir: PathBuf,
        /// Key store passphrase.
        passphrase: Secret,
        /// Generation options.
        options: SelfSignedOptions,
    },
}

/// One signing request.
#[derive(Debug, Clone)]
pub struct SignRequest {
    /// Input document.
    pub input: PathBuf,
    /// Explicit output path; the naming policy applies when absent.
    pub output: Option<PathBuf>,
    /// Certificate source.
    pub credential: SigningCredential,
    /// Existing unsigned signature field to fill.
    pub field_name: Option<String>,
    /// 1-based page for a new widget.
    pub page: u32,
    /// Draw a visible widget.
    pub visible: bool,
    /// Widget rectangle (`X,Y,W,H` when visible).
    pub rect: Option<PageBox>,
    /// Signer display name for the appearance/`/Name`.
    pub name: Option<String>,
    /// Signing reason.
    pub reason: Option<String>,
    /// Signing location.
    pub location: Option<String>,
    /// Extra appearance label line.
    pub label: Option<String>,
    /// Optional PNG/JPEG appearance image.
    pub image: Option<PathBuf>,
    /// Fixed signing time (tests/deterministic mode); the local clock
    /// when absent.
    pub signing_time: Option<OffsetDateTime>,
}

/// One verification request.
#[derive(Debug, Clone)]
pub struct VerifyRequest {
    /// Input document.
    pub input: PathBuf,
    /// Trust anchor PEM/DER files or directories.
    pub trust: Vec<PathBuf>,
    /// Local revocation JSON file.
    pub revocation: Option<PathBuf>,
}

/// One clearing request.
#[derive(Debug, Clone)]
pub struct ClearRequest {
    /// Input document.
    pub input: PathBuf,
    /// Explicit output path.
    pub output: Option<PathBuf>,
    /// Which signatures to remove.
    pub selection: SignatureSelection,
    /// Explicit user confirmation (`--yes` in the CLI, a checkbox in
    /// the GUI).
    pub confirmed: bool,
}

/// A request runnable by both frontends.
// Each variant carries a whole request; boxing would obscure the shared API.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum SigningRequest {
    /// Create one signature.
    Sign(SignRequest),
    /// Verify every signature.
    Verify(VerifyRequest),
    /// Remove signatures.
    Clear(ClearRequest),
}

impl SigningRequest {
    /// Stable verb name (`sign`, `verify`, `clear`).
    #[must_use]
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Sign(_) => "sign",
            Self::Verify(_) => "verify",
            Self::Clear(_) => "clear",
        }
    }

    /// Input path.
    #[must_use]
    pub fn input(&self) -> &Path {
        match self {
            Self::Sign(request) => &request.input,
            Self::Verify(request) => &request.input,
            Self::Clear(request) => &request.input,
        }
    }
}

/// Per-signature verification result, shared by JSON and the GUI.
#[derive(Debug, Clone, Serialize)]
pub struct SignatureReport {
    /// Zero-based signature index.
    pub index: usize,
    /// Signature field name.
    pub field: Option<String>,
    /// Signer common name.
    pub signer: Option<String>,
    /// Signer subject.
    pub subject: Option<String>,
    /// Signer issuer.
    pub issuer: Option<String>,
    /// Signer serial (upper-case hex).
    pub serial: Option<String>,
    /// Certificate validity start.
    pub not_before: Option<String>,
    /// Certificate validity end.
    pub not_after: Option<String>,
    /// `signing-time` from the CMS attribute (UTC, from the local clock).
    pub signing_time: Option<String>,
    /// Always `local-clock`: no timestamp authority is involved.
    pub signing_time_source: &'static str,
    /// Digest algorithm.
    pub digest_algorithm: Option<String>,
    /// Signature algorithm.
    pub signature_algorithm: Option<String>,
    /// [`INTEGRITY_VALID`] or [`INTEGRITY_INVALID`].
    pub integrity: &'static str,
    /// [`TRUST_TRUSTED`] or [`TRUST_UNTRUSTED`].
    pub trust: &'static str,
    /// Certificate validity/revocation status.
    pub certificate: &'static str,
    /// Whether the local revocation list marked the certificate.
    pub revoked: bool,
    /// [`MODIFICATION_INTACT`], [`MODIFICATION_UPDATED`], or
    /// [`MODIFICATION_MODIFIED`].
    pub modification: &'static str,
    /// Whether the message digest attribute matched the covered bytes.
    pub message_digest_valid: bool,
    /// Whether the CMS signature verified.
    pub signature_valid: bool,
    /// ESS certificate hash check (`None` when absent).
    pub ess_cert_hash_valid: Option<bool>,
    /// Chain subjects from signer to trust anchor (or as far as known).
    pub chain: Vec<String>,
    /// Plain-language detail for failures.
    pub detail: Option<String>,
}

impl SignatureReport {
    /// Whether this signature satisfies every check.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.integrity == INTEGRITY_VALID
            && self.trust == TRUST_TRUSTED
            && self.certificate == CERT_VALID
            && !self.revoked
            && self.modification != MODIFICATION_MODIFIED
    }
}

/// Result of verifying one document.
#[derive(Debug, Clone, Serialize)]
pub struct VerificationReport {
    /// Input path as given.
    pub input: String,
    /// One entry per signature, in file order.
    pub signatures: Vec<SignatureReport>,
    /// Whether there were no signatures at all.
    pub no_signatures: bool,
    /// Whether every signature is valid, trusted, and intact.
    pub all_valid_and_trusted: bool,
    /// Number of loaded trust anchors.
    pub trust_anchors: usize,
    /// Number of loaded revocation entries.
    pub revocation_entries: usize,
}

impl VerificationReport {
    /// One-line summary using the shared status vocabulary.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.no_signatures {
            return "verification completed with a negative result: no signatures found".to_owned();
        }
        let parts: Vec<String> = self
            .signatures
            .iter()
            .map(|signature| {
                format!(
                    "#{} {}: integrity={} trust={} certificate={} modification={}",
                    signature.index,
                    signature.field.as_deref().unwrap_or("(unnamed)"),
                    signature.integrity,
                    signature.trust,
                    signature.certificate,
                    signature.modification
                )
            })
            .collect();
        if self.all_valid_and_trusted {
            format!(
                "{} signature(s) verified: all valid and trusted",
                self.signatures.len()
            )
        } else {
            format!(
                "verification completed with a negative result: {}",
                parts.join("; ")
            )
        }
    }
}

/// Progress steps of a signing request.
const SIGN_STEPS: u32 = 6;
/// Progress steps of a verification request.
const VERIFY_STEPS: u32 = 4;
/// Progress steps of a clearing request.
const CLEAR_STEPS: u32 = 3;

fn cancelled() -> MpdfuError {
    MpdfuError::cancelled("the signing operation was cancelled")
}

fn check_cancelled(observer: &dyn SecurityProgressObserver) -> Result<()> {
    if observer.is_cancelled() {
        return Err(cancelled());
    }
    Ok(())
}

fn open_input(path: &Path, context: &OperationContext) -> Result<Document> {
    let password = context.password_text();
    PdfEngine::new().open(path, password.as_deref())
}

/// The local clock, falling back to UTC when the platform offset is
/// unavailable. Always labelled as locally derived in reports.
#[must_use]
pub fn local_now() -> OffsetDateTime {
    OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc())
}

fn deterministic_time() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(946_684_800).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

fn signing_time(request: &SignRequest, context: &OperationContext) -> OffsetDateTime {
    if let Some(time) = request.signing_time {
        return time;
    }
    if context.deterministic {
        deterministic_time()
    } else {
        local_now()
    }
}

/// PDF date string `D:YYYYMMDDHHmmSSOHH'mm'` in the value's own offset.
#[must_use]
pub fn pdf_date(time: OffsetDateTime) -> String {
    let offset = time.offset().whole_seconds();
    let (sign, offset) = if offset < 0 {
        ('-', -offset)
    } else {
        ('+', offset)
    };
    let hours = offset / 3600;
    let minutes = (offset % 3600) / 60;
    let zone = if offset == 0 {
        "Z".to_owned()
    } else {
        format!("{sign}{hours:02}'{minutes:02}'")
    };
    format!(
        "D:{:04}{:02}{:02}{:02}{:02}{:02}{zone}",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second()
    )
}

/// Human-readable local time for the appearance, for example
/// `2026-12-16 10:00:00 +01:00`.
#[must_use]
pub fn display_time(time: OffsetDateTime) -> String {
    let offset = time.offset().whole_seconds();
    let (sign, offset) = if offset < 0 {
        ('-', -offset)
    } else {
        ('+', offset)
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {sign}{:02}:{:02}",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        offset / 3600,
        (offset % 3600) / 60
    )
}

fn cms_date_time(time: OffsetDateTime) -> Result<der::DateTime> {
    let utc = time.to_offset(UtcOffset::UTC);
    der::DateTime::new(
        u16::try_from(utc.year()).unwrap_or(1970),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
    )
    .map_err(|err| MpdfuError::internal(format!("could not encode the signing time: {err}")))
}

fn plan_output(
    context: &OperationContext,
    input: &Path,
    explicit: Option<&PathBuf>,
    operation: Operation,
) -> Result<PathBuf> {
    let output = match explicit {
        Some(path) => context.ensure_output_writable(path)?,
        None => context.plan_output(input, &operation)?,
    };
    context.ensure_output_not_input(input, &output)?;
    Ok(output)
}

fn plan_clear_output(
    context: &OperationContext,
    input: &Path,
    explicit: Option<&PathBuf>,
) -> Result<PathBuf> {
    let output = if let Some(path) = explicit {
        context.ensure_output_writable(path)?
    } else {
        let directory = context
            .out_dir
            .clone()
            .or_else(|| input.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let stem = input.file_stem().map_or_else(
            || "document".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        let extension = input.extension().map_or_else(
            || "pdf".to_owned(),
            |extension| extension.to_string_lossy().into_owned(),
        );
        context.ensure_output_writable(&directory.join(format!("{stem}-clear.{extension}")))?
    };
    context.ensure_output_not_input(input, &output)?;
    Ok(output)
}

/// Run one signing request on the shared job path.
///
/// # Errors
/// Follows the runtime taxonomy: usage `2` for bad flags, input `3`,
/// password `4`, unsupported `5`, collision `6`, cancelled `8`,
/// internal `9`. A completed verification with any untrusted, invalid,
/// expired, revoked, or modified signature returns the
/// `verification-negative` error (exit `1`).
pub fn execute_signing_request(
    request: &SigningRequest,
    context: &OperationContext,
    observer: &mut dyn SecurityProgressObserver,
) -> Result<CommandOutcome> {
    match request {
        SigningRequest::Sign(request) => execute_sign(request, context, observer),
        SigningRequest::Verify(request) => execute_verify(request, context, observer),
        SigningRequest::Clear(request) => execute_clear(request, context, observer),
    }
}

// Signing is one ordered transaction; splitting it would hide that flow.
#[allow(clippy::too_many_lines)]
fn execute_sign(
    request: &SignRequest,
    context: &OperationContext,
    observer: &mut dyn SecurityProgressObserver,
) -> Result<CommandOutcome> {
    observer.progress(0, SIGN_STEPS, "opening the document");
    check_cancelled(observer)?;
    let mut document = open_input(&request.input, context)?;
    let was_encrypted = document.was_encrypted();

    observer.progress(1, SIGN_STEPS, "loading the certificate");
    check_cancelled(observer)?;
    let material = resolve_credential(&request.credential)?;

    observer.progress(2, SIGN_STEPS, "preparing the signature");
    check_cancelled(observer)?;
    let now = signing_time(request, context);
    let page_info = document.page_info(request.page)?;
    let rect = if request.visible {
        Some(request.rect.unwrap_or_else(|| {
            let width = page_info.width_points.max(260.0);
            let height = page_info.height_points.max(120.0);
            let box_width = 200.0_f64.min(width - 40.0);
            let box_height = 70.0_f64.min(height - 40.0);
            PageBox {
                x1: width - 20.0 - box_width,
                y1: 20.0,
                x2: width - 20.0,
                y2: 20.0 + box_height,
            }
        }))
    } else {
        None
    };
    let common_name = material
        .leaf()
        .subject_common_name()
        .unwrap_or_else(|| material.label.clone());
    let mut lines = Vec::new();
    if let Some(label) = &request.label {
        lines.push(label.clone());
    }
    lines.push(format!("Digitally signed by: {common_name}"));
    if let Some(reason) = &request.reason {
        lines.push(format!("Reason: {reason}"));
    }
    if let Some(location) = &request.location {
        lines.push(format!("Location: {location}"));
    }
    lines.push(format!("Date: {} (local clock)", display_time(now)));
    let image = match &request.image {
        Some(path) => Some(load_appearance_image(path)?),
        None => None,
    };
    let spec = SignatureSpec {
        field_name: request.field_name.clone(),
        page: request.page,
        rect,
        appearance: SignatureAppearance { lines, image },
        signer_name: Some(request.name.clone().unwrap_or_else(|| common_name.clone())),
        reason: request.reason.clone(),
        location: request.location.clone(),
        signing_time: Some(pdf_date(now)),
        capacity: mpdfu_engine::SIGNATURE_CONTENTS_CAPACITY,
    };
    let prepared = document.prepare_signature(&spec)?;

    observer.progress(3, SIGN_STEPS, "creating the cryptographic signature");
    check_cancelled(observer)?;
    let signed_data = prepared.signed_data();
    let cms = build_detached_cms(&material, &signed_data, cms_date_time(now)?)?;
    let bytes = prepared.embed_cms(&cms)?;

    observer.progress(4, SIGN_STEPS, "checking the written signature");
    check_cancelled(observer)?;
    let reopened = Document::open_from_bytes(&bytes, None)?;
    let entries = reopened.signature_entries();
    let Some(entry) = entries.last() else {
        return Err(MpdfuError::internal(
            "the appended signature could not be read back",
        ));
    };
    let covered = reopened.signed_data(entry)?;
    let check = verify_detached_cms(&entry.contents, &covered);
    if !check.is_valid() {
        return Err(MpdfuError::internal(format!(
            "the produced signature failed its own verification: {}",
            check
                .detail
                .unwrap_or_else(|| "unknown CMS problem".to_owned())
        )));
    }

    observer.progress(5, SIGN_STEPS, "writing the signed document");
    let output = plan_output(
        context,
        &request.input,
        request.output.as_ref(),
        Operation::Sign,
    )?;
    let write = context.write_output(&output, &bytes)?;

    let mut warnings: Vec<String> = vec![
        "the signing time comes from the local system clock; there is no trusted timestamp"
            .to_owned(),
        "trust is local only: no online certificate status or revocation check was made".to_owned(),
    ];
    if was_encrypted {
        warnings.push(
            "the input was encrypted; the signed output is not encrypted (signatures must be applied to the final bytes)"
                .to_owned(),
        );
    }
    let info = material.info();
    let result = json!({
        "operation": "sign",
        "input": request.input.display().to_string(),
        "output": output.display().to_string(),
        "written": matches!(write, mpdfu_runtime::command::WriteOutcome::Written),
        "field": prepared.field_name(),
        "page": request.page,
        "visible": request.visible,
        "rect": rect.map(|box_| json!([box_.x1, box_.y1, box_.x2 - box_.x1, box_.y2 - box_.y1])),
        "signer": info,
        "signing_time": pdf_date(now),
        "signing_time_source": "local-clock",
        "subfilter": "ETSI.CAdES.detached",
        "cms_bytes": cms.len(),
        "byte_range": prepared.byte_range().to_vec(),
        "signature_count": entries.len(),
    });
    let summary = format!(
        "signed '{}' as '{}' ({}), field '{}'",
        request.input.display(),
        common_name,
        info.key_algorithm,
        prepared.field_name()
    );
    let mut detail = String::new();
    let _ = writeln!(detail, "Signer: {}", info.subject);
    let _ = writeln!(detail, "Issuer: {}", info.issuer);
    let _ = writeln!(
        detail,
        "Certificate validity: {} to {}",
        info.not_before, info.not_after
    );
    let _ = writeln!(detail, "Signing time: {} (local clock)", display_time(now));
    let _ = writeln!(detail, "Output: {}", output.display());
    let mut outcome = CommandOutcome::new(summary)
        .inputs(vec![request.input.clone()])
        .outputs(vec![output])
        .detail(detail)
        .data(result);
    for warning in warnings {
        outcome = outcome.warning(warning);
    }
    Ok(outcome)
}

fn load_appearance_image(path: &Path) -> Result<mpdfu_engine::PdfImage> {
    let image = image::open(path).map_err(|err| {
        MpdfuError::usage(format!(
            "could not read the signature image '{}': {err}",
            path.display()
        ))
    })?;
    let rgb = image.to_rgb8();
    let (width, height) = (rgb.width(), rgb.height());
    mpdfu_engine::PdfImage::new(
        width,
        height,
        mpdfu_engine::ImageColorSpace::Rgb,
        rgb.into_raw(),
    )
}

fn resolve_credential(credential: &SigningCredential) -> Result<SignerMaterial> {
    match credential {
        SigningCredential::Pkcs12 {
            path,
            password,
            label,
            store,
        } => {
            let material = load_pkcs12(path, password, label.as_deref())?;
            match store {
                Some(target) => {
                    CertificateStore::new(target.dir.clone(), &target.passphrase)
                        .save(&material)?;
                    Ok(material)
                }
                None => Ok(material),
            }
        }
        SigningCredential::Pem {
            certificate,
            key,
            key_password,
            label,
            store,
        } => {
            let material = load_pem(certificate, key, key_password.as_ref(), label.as_deref())?;
            match store {
                Some(target) => {
                    CertificateStore::new(target.dir.clone(), &target.passphrase)
                        .save(&material)?;
                    Ok(material)
                }
                None => Ok(material),
            }
        }
        SigningCredential::KeyStore {
            dir,
            passphrase,
            label,
        } => CertificateStore::new(dir.clone(), passphrase).load(label),
        SigningCredential::GenerateSelfSigned {
            dir,
            passphrase,
            options,
        } => {
            let material = generate_self_signed(options)?;
            CertificateStore::new(dir.clone(), passphrase).save(&material)?;
            Ok(material)
        }
    }
}

fn execute_verify(
    request: &VerifyRequest,
    context: &OperationContext,
    observer: &mut dyn SecurityProgressObserver,
) -> Result<CommandOutcome> {
    observer.progress(0, VERIFY_STEPS, "opening the document");
    check_cancelled(observer)?;
    let password = context.password_text();
    let document = PdfEngine::new().open(&request.input, password.as_deref())?;
    observer.progress(1, VERIFY_STEPS, "loading local trust data");
    check_cancelled(observer)?;
    let anchors = load_trust_anchors(&request.trust)?;
    let revocation = RevocationList::load(request.revocation.as_deref())?;
    observer.progress(2, VERIFY_STEPS, "checking signatures");
    check_cancelled(observer)?;
    let report = verify_document_with(
        &document,
        &request.input,
        &anchors,
        &revocation,
        SystemTime::now(),
    )?;
    observer.progress(3, VERIFY_STEPS, "done");

    let detail = verification_detail(&report);
    let data = serde_json::to_value(&report).map_err(|err| {
        MpdfuError::internal(format!(
            "could not serialise the verification report: {err}"
        ))
    })?;
    if report.all_valid_and_trusted {
        Ok(CommandOutcome::new(report.summary())
            .inputs(vec![request.input.clone()])
            .detail(detail)
            .data(data))
    } else {
        Err(MpdfuError::verification_negative(report.summary()))
    }
}

fn verification_detail(report: &VerificationReport) -> String {
    let mut detail = String::new();
    let _ = writeln!(detail, "Input: {}", report.input);
    let _ = writeln!(detail, "Trust anchors: {}", report.trust_anchors);
    let _ = writeln!(detail, "Revocation entries: {}", report.revocation_entries);
    if report.no_signatures {
        detail.push_str("No signatures found.\n");
    }
    for signature in &report.signatures {
        let _ = writeln!(
            detail,
            "#{} field={} signer={} integrity={} trust={} certificate={} modification={}",
            signature.index,
            signature.field.as_deref().unwrap_or("(unnamed)"),
            signature.signer.as_deref().unwrap_or("(unknown)"),
            signature.integrity,
            signature.trust,
            signature.certificate,
            signature.modification
        );
        if let (Some(not_before), Some(not_after)) = (&signature.not_before, &signature.not_after) {
            let _ = writeln!(detail, "  validity: {not_before} to {not_after}");
        }
        if let Some(signing_time) = &signature.signing_time {
            let _ = writeln!(detail, "  signing time: {signing_time} (local clock)");
        }
        if let Some(chain) = signature.chain.last() {
            let _ = writeln!(detail, "  chain ends at: {chain}");
        }
        if let Some(problem) = &signature.detail {
            let _ = writeln!(detail, "  detail: {problem}");
        }
    }
    detail
}

/// Verify every signature of an already opened document against the
/// given local trust data.
///
/// # Errors
/// Unsupported category when a signature's byte range cannot be read.
pub fn verify_document_with(
    document: &Document,
    input: &Path,
    anchors: &[x509_cert::Certificate],
    revocation: &RevocationList,
    now: SystemTime,
) -> Result<VerificationReport> {
    let entries = document.signature_entries();
    let mut signatures = Vec::with_capacity(entries.len());
    for entry in &entries {
        signatures.push(analyze_signature(
            document, entry, &entries, anchors, revocation, now,
        )?);
    }
    let no_signatures = signatures.is_empty();
    let all_valid_and_trusted = !no_signatures && signatures.iter().all(SignatureReport::ok);
    Ok(VerificationReport {
        input: input.display().to_string(),
        signatures,
        no_signatures,
        all_valid_and_trusted,
        trust_anchors: anchors.len(),
        revocation_entries: revocation.len(),
    })
}

fn analyze_signature(
    document: &Document,
    entry: &SignatureEntry,
    all_entries: &[SignatureEntry],
    anchors: &[x509_cert::Certificate],
    revocation: &RevocationList,
    now: SystemTime,
) -> Result<SignatureReport> {
    let signed_data = document.signed_data(entry)?;
    let cms = verify_detached_cms(&entry.contents, &signed_data);
    let modification = modification_status(entry, all_entries);
    let (trust, certificate, revoked, chain) = match &cms.signer_certificate {
        Some(certificate) => {
            let outcome = evaluate_trust(
                certificate,
                &cms.embedded_certificates,
                anchors,
                revocation,
                now,
            );
            (
                outcome.trust,
                outcome.certificate,
                outcome.revoked,
                outcome.chain,
            )
        }
        None => (TRUST_UNTRUSTED, CERT_UNKNOWN, false, Vec::new()),
    };
    let integrity = if cms.is_valid() {
        INTEGRITY_VALID
    } else {
        INTEGRITY_INVALID
    };
    let (not_before, not_after) = match &cms.signer_certificate {
        Some(certificate) => (
            Some(crate::certificate::cert_time_text(
                certificate.tbs_certificate().validity().not_before,
            )),
            Some(crate::certificate::cert_time_text(
                certificate.tbs_certificate().validity().not_after,
            )),
        ),
        None => (None, None),
    };
    let mut detail = cms.detail.clone();
    if modification == MODIFICATION_MODIFIED {
        detail = Some(match detail {
            Some(detail) => format!(
                "{detail}; the document changed after this signature and the change is not signed"
            ),
            None => {
                "the document changed after this signature and the change is not signed".to_owned()
            }
        });
    }
    Ok(SignatureReport {
        index: entry.index,
        field: entry.field_name.clone(),
        signer: cms.signer_common_name.clone(),
        subject: cms.signer_subject.clone(),
        issuer: cms.signer_issuer.clone(),
        serial: cms.signer_serial_hex.clone(),
        not_before,
        not_after,
        signing_time: cms.signing_time.clone(),
        signing_time_source: "local-clock",
        digest_algorithm: cms.digest_algorithm.clone(),
        signature_algorithm: cms.signature_algorithm.clone(),
        integrity,
        trust,
        certificate,
        revoked,
        modification,
        message_digest_valid: cms.message_digest_valid,
        signature_valid: cms.signature_valid,
        ess_cert_hash_valid: cms.ess_cert_hash_valid,
        chain,
        detail,
    })
}

/// Classify bytes after the signed revision: another signature or an
/// unsigned change.
fn modification_status(entry: &SignatureEntry, all_entries: &[SignatureEntry]) -> &'static str {
    let Some(end) = entry.covered_end() else {
        return MODIFICATION_MODIFIED;
    };
    if entry.byte_range.first().copied().unwrap_or(1) != 0 {
        return MODIFICATION_MODIFIED;
    }
    if entry.file_len <= end {
        return MODIFICATION_INTACT;
    }
    let signed_again = all_entries.iter().any(|other| {
        other.index != entry.index
            && other.byte_range.len() == 4
            && other.byte_range[2] > end
            && other.covered_end() == Some(entry.file_len)
    });
    if signed_again {
        MODIFICATION_UPDATED
    } else {
        MODIFICATION_MODIFIED
    }
}

struct TrustOutcome {
    trust: &'static str,
    certificate: &'static str,
    revoked: bool,
    chain: Vec<String>,
}

fn evaluate_trust(
    signer: &x509_cert::Certificate,
    embedded: &[x509_cert::Certificate],
    anchors: &[x509_cert::Certificate],
    revocation: &RevocationList,
    now: SystemTime,
) -> TrustOutcome {
    let mut chain = Vec::new();
    let mut certificate_status = if signer.valid_at(now) {
        CERT_VALID
    } else {
        validity_failure(signer, now)
    };
    let signer_info = SignerMaterialInfo::from_certificate(signer);
    let revoked = revocation_marks(&signer_info, revocation);
    if revoked {
        certificate_status = CERT_REVOKED;
    }
    let mut trust = TRUST_UNTRUSTED;
    let mut current = signer.clone();
    for _depth in 0..10 {
        chain.push(current.subject_display());
        if anchors.iter().any(|anchor| {
            anchor
                .to_der()
                .ok()
                .zip(current.to_der().ok())
                .is_some_and(|(left, right)| left == right)
        }) {
            trust = TRUST_TRUSTED;
            break;
        }
        let issuer = embedded
            .iter()
            .chain(anchors.iter())
            .find(|candidate| {
                candidate.tbs_certificate().subject() == current.tbs_certificate().issuer()
                    && certificate_signed_by(&current, candidate)
            })
            .cloned();
        let Some(issuer) = issuer else { break };
        if !issuer.valid_at(now) && certificate_status == CERT_VALID {
            certificate_status = validity_failure(&issuer, now);
        }
        if revocation_marks(&SignerMaterialInfo::from_certificate(&issuer), revocation) {
            certificate_status = CERT_REVOKED;
        }
        current = issuer;
    }
    TrustOutcome {
        trust,
        certificate: certificate_status,
        revoked,
        chain,
    }
}

fn validity_failure(certificate: &x509_cert::Certificate, now: SystemTime) -> &'static str {
    let Ok(now) = now.duration_since(UNIX_EPOCH) else {
        return CERT_UNKNOWN;
    };
    let not_before = certificate
        .tbs_certificate()
        .validity()
        .not_before
        .to_unix_duration();
    let not_after = certificate
        .tbs_certificate()
        .validity()
        .not_after
        .to_unix_duration();
    if now < not_before {
        CERT_NOT_YET_VALID
    } else if now > not_after {
        CERT_EXPIRED
    } else {
        CERT_VALID
    }
}

/// The subset of [`CertificateInfo`] needed for revocation matching.
struct SignerMaterialInfo {
    serial_hex: String,
    sha256_fingerprint: String,
}

impl SignerMaterialInfo {
    fn from_certificate(certificate: &x509_cert::Certificate) -> Self {
        use sha2::Digest;
        let serial =
            crate::certificate::hex_upper(certificate.tbs_certificate().serial_number().as_bytes());
        let fingerprint = certificate
            .to_der()
            .map(|der| crate::certificate::hex_upper(&sha2::Sha256::digest(&der)))
            .unwrap_or_default();
        Self {
            serial_hex: serial,
            sha256_fingerprint: fingerprint,
        }
    }
}

fn revocation_marks(info: &SignerMaterialInfo, revocation: &RevocationList) -> bool {
    {
        let certificate_info = CertificateInfo {
            label: String::new(),
            subject: String::new(),
            common_name: None,
            issuer: String::new(),
            serial_hex: info.serial_hex.clone(),
            not_before: String::new(),
            not_after: String::new(),
            key_algorithm: String::new(),
            self_signed: false,
            sha256_fingerprint: info.sha256_fingerprint.clone(),
        };
        revocation.is_revoked(&certificate_info)
    }
}

fn execute_clear(
    request: &ClearRequest,
    context: &OperationContext,
    observer: &mut dyn SecurityProgressObserver,
) -> Result<CommandOutcome> {
    if !request.confirmed {
        return Err(MpdfuError::usage(
            "removing signatures destroys their integrity guarantees; confirm with --yes",
        ));
    }
    let started = Instant::now();
    observer.progress(0, CLEAR_STEPS, "opening the document");
    check_cancelled(observer)?;
    let mut document = open_input(&request.input, context)?;
    observer.progress(1, CLEAR_STEPS, "removing signatures");
    check_cancelled(observer)?;
    let report: ClearReport = document.clear_signatures(&request.selection)?;
    observer.progress(2, CLEAR_STEPS, "writing the document");
    let output = plan_clear_output(context, &request.input, request.output.as_ref())?;
    let bytes = document.to_bytes()?;
    let write = context.write_output(&output, &bytes)?;

    if let Some(logger) = mpdfu_runtime::logging::global() {
        let event = Event::new("clear-signatures", started.elapsed(), Outcome::Success, 0)
            .field("input", request.input.display().to_string())
            .field("output", output.display().to_string())
            .field("cleared", report.cleared.len().to_string());
        let _ = logger.event(&event);
    }

    let cleared: Vec<Value> = report
        .cleared
        .iter()
        .map(|signature| {
            json!({
                "index": signature.index,
                "field": signature.field_name,
            })
        })
        .collect();
    let result = json!({
        "operation": "clear",
        "input": request.input.display().to_string(),
        "output": output.display().to_string(),
        "written": matches!(write, mpdfu_runtime::command::WriteOutcome::Written),
        "cleared": cleared,
        "remaining": report.remaining,
    });
    let summary = format!(
        "cleared {} signature(s) from '{}'",
        report.cleared.len(),
        request.input.display()
    );
    Ok(CommandOutcome::new(summary)
        .inputs(vec![request.input.clone()])
        .outputs(vec![output])
        .warning(
            "the cleared output no longer carries the removed signatures' integrity guarantees",
        )
        .data(result))
}

/// List certificates in the protected key store.
///
/// # Errors
/// Password category for a wrong passphrase.
pub fn list_certificates(dir: &Path, passphrase: &Secret) -> Result<Vec<CertificateInfo>> {
    CertificateStore::new(dir, passphrase).list()
}

/// Delete one certificate from the protected key store.
///
/// # Errors
/// Usage category when the label is unknown; password category for a
/// wrong passphrase.
pub fn delete_certificate(dir: &Path, passphrase: &Secret, label: &str) -> Result<()> {
    CertificateStore::new(dir, passphrase).delete(label)
}

/// Subject fields accepted from a frontend, re-exported for convenience.
pub use crate::certificate::CertificateSubject as SubjectFields;

/// Build [`SelfSignedOptions`] from optional frontend values.
#[must_use]
pub fn self_signed_options(
    subject: CertificateSubject,
    validity_days: Option<u32>,
    algorithm: Option<KeyAlgorithm>,
    rsa_bits: Option<usize>,
    label: Option<String>,
) -> SelfSignedOptions {
    SelfSignedOptions {
        subject,
        validity_days: validity_days.unwrap_or(365),
        algorithm: algorithm.unwrap_or_default(),
        rsa_bits: rsa_bits.unwrap_or(2048),
        label,
    }
}

/// Convenience: verify a path with local trust data and return the report
/// (used by the GUI, which renders negative results instead of exiting).
///
/// # Errors
/// Same categories as [`PdfEngine::open`].
pub fn verify_path(
    path: &Path,
    password: Option<&str>,
    trust: &[PathBuf],
    revocation: Option<&Path>,
) -> Result<VerificationReport> {
    let document = PdfEngine::new().open(path, password)?;
    let anchors = load_trust_anchors(trust)?;
    let revocation = RevocationList::load(revocation)?;
    verify_document_with(&document, path, &anchors, &revocation, SystemTime::now())
}

/// Ensure the shared status vocabulary is covered (compile-time check
/// that every documented status has one distinct spelling).
#[must_use]
pub fn status_vocabulary() -> Vec<&'static str> {
    vec![
        INTEGRITY_VALID,
        INTEGRITY_INVALID,
        TRUST_TRUSTED,
        TRUST_UNTRUSTED,
        CERT_VALID,
        CERT_EXPIRED,
        CERT_NOT_YET_VALID,
        CERT_REVOKED,
        CERT_UNKNOWN,
        MODIFICATION_INTACT,
        MODIFICATION_UPDATED,
        MODIFICATION_MODIFIED,
    ]
}

/// Empty observer, re-exported so callers need one import.
pub type SilentObserver = NoopObserver;

#[cfg(test)]
mod tests {
    use super::{
        CERT_EXPIRED, CERT_VALID, INTEGRITY_VALID, MODIFICATION_INTACT, MODIFICATION_MODIFIED,
        MODIFICATION_UPDATED, SignatureEntry, TRUST_TRUSTED, TRUST_UNTRUSTED, display_time,
        modification_status, pdf_date, status_vocabulary,
    };
    use time::macros::datetime;

    fn entry(index: usize, ranges: [u64; 4], file_len: u64) -> SignatureEntry {
        SignatureEntry {
            index,
            field_name: None,
            byte_range: ranges.to_vec(),
            contents: Vec::new(),
            subfilter: None,
            signer_name: None,
            reason: None,
            location: None,
            signing_time: None,
            page: None,
            rect: None,
            file_len,
        }
    }

    #[test]
    fn pdf_date_uses_the_local_offset() {
        let time = datetime!(2026-12-16 10:11:12 +1);
        assert_eq!(pdf_date(time), "D:20261216101112+01'00'");
        let utc = datetime!(2026-12-16 10:11:12 UTC);
        assert_eq!(pdf_date(utc), "D:20261216101112Z");
        assert_eq!(display_time(time), "2026-12-16 10:11:12 +01:00");
    }

    #[test]
    fn modification_status_separates_signed_updates_from_changes() {
        // First signature ends at 100 of a 150-byte file that a second
        // signature covers up to 150.
        let first = entry(0, [0, 40, 60, 40], 150);
        let second = entry(1, [0, 100, 120, 30], 150);
        assert_eq!(
            modification_status(&first, &[first.clone(), second.clone()]),
            MODIFICATION_UPDATED
        );
        assert_eq!(
            modification_status(&second, &[first.clone(), second.clone()]),
            MODIFICATION_INTACT
        );
        // Unsigned trailing bytes are a modification.
        let modified = entry(0, [0, 40, 60, 40], 160);
        assert_eq!(
            modification_status(&modified, &[modified.clone()]),
            MODIFICATION_MODIFIED
        );
    }

    #[test]
    fn vocabulary_entries_are_distinct() {
        let vocabulary = status_vocabulary();
        let unique: std::collections::HashSet<&str> = vocabulary.iter().copied().collect();
        assert_eq!(unique.len(), vocabulary.len());
        assert!(vocabulary.contains(&INTEGRITY_VALID));
        assert!(vocabulary.contains(&TRUST_TRUSTED));
        assert!(vocabulary.contains(&TRUST_UNTRUSTED));
        assert!(vocabulary.contains(&CERT_VALID));
        assert!(vocabulary.contains(&CERT_EXPIRED));
    }
}
