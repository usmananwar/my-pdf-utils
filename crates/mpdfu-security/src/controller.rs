//! Frontend-neutral GUI state for the security screen.
//!
//! [`SecurityForm`] holds exactly what the screen edits, turns it into a
//! [`SecurityRequest`], and runs it through the same [`execute_request`]
//! the CLI uses. The screen adds widgets, the job manager, and bundle
//! strings; nothing here renders.

use std::path::PathBuf;

use mpdfu_engine::{PageBox, Permission, PermissionSet, SignatureSelection};
use mpdfu_runtime::command::{CommandOutcome, OperationContext};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, Result};
use serde_json::Value;

use crate::certificate::{CertificateInfo, CertificateStore, CertificateSubject, KeyAlgorithm};
use crate::encryption::{
    PermissionEdits, SecurityProgressObserver, SecurityRequest, execute_request,
};
use crate::signing::{
    ClearRequest, KeyStoreTarget, SignRequest, SigningCredential, SigningRequest,
    VerificationReport, VerifyRequest, execute_signing_request, self_signed_options,
};

/// One runnable action of the security screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityAction {
    /// Report the protection status and current permissions.
    Inspect,
    /// Encrypt (or re-encrypt) with the entered passwords and checkboxes.
    Encrypt,
    /// Apply the checkbox permissions to an already encrypted document.
    Update,
    /// Remove encryption and permissions.
    Decrypt,
}

/// Editable state of the security screen.
///
/// The `Debug` output redacts the password fields; they are masked in the
/// UI and never logged.
#[derive(Clone)]
pub struct SecurityForm {
    /// Input document path.
    pub input: String,
    /// Explicit output path; empty means the naming policy.
    pub output: String,
    /// Output directory override.
    pub out_dir: String,
    /// Password of the input document.
    pub current_password: String,
    /// New open (user) password.
    pub user_password: String,
    /// New owner password.
    pub owner_password: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only, write nothing.
    pub dry_run: bool,
    /// Permissions shown as checkboxes.
    pub permissions: PermissionSet,
    /// Destructive-action confirmation (decrypt/removal).
    pub confirmed: bool,
    /// Permissions read by the last inspection, when one ran.
    pub inspected_permissions: Option<PermissionSet>,
}

impl std::fmt::Debug for SecurityForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecurityForm")
            .field("input", &self.input)
            .field("output", &self.output)
            .field("out_dir", &self.out_dir)
            .field("current_password", &"[redacted]")
            .field("user_password", &"[redacted]")
            .field("owner_password", &"[redacted]")
            .field("overwrite", &self.overwrite)
            .field("dry_run", &self.dry_run)
            .field("permissions", &self.permissions)
            .field("confirmed", &self.confirmed)
            .field("inspected_permissions", &self.inspected_permissions)
            .finish()
    }
}

impl Default for SecurityForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            out_dir: String::new(),
            current_password: String::new(),
            user_password: String::new(),
            owner_password: String::new(),
            overwrite: false,
            dry_run: false,
            permissions: PermissionSet::all(),
            confirmed: false,
            inspected_permissions: None,
        }
    }
}

fn optional_password(text: &str) -> Option<Secret> {
    if text.is_empty() {
        None
    } else {
        Some(Secret::from_text(text))
    }
}

fn optional_path(text: &str) -> Option<PathBuf> {
    if text.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

/// Edits turning `base` into `target`.
fn edits_between(base: PermissionSet, target: PermissionSet) -> Result<PermissionEdits> {
    let mut edits = PermissionEdits::new();
    for permission in Permission::ALL {
        if base.allows(permission) != target.allows(permission) {
            edits.set(permission, target.allows(permission))?;
        }
    }
    Ok(edits)
}

impl SecurityForm {
    /// Shared operation context for a request run from the screen.
    ///
    /// The GUI never prompts (`yes` is set) and never writes JSON itself;
    /// the current password travels as a redacted [`Secret`].
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: optional_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            yes: true,
            json: false,
            quiet: false,
            verbose: false,
            deterministic: false,
            password: optional_password(&self.current_password),
        }
    }

    /// Build the request for `action`.
    ///
    /// # Errors
    /// Usage error for a missing input, an update before an inspection
    /// (the current permissions would be unknown), or an unconfirmed
    /// decrypt.
    pub fn build_request(&self, action: SecurityAction) -> Result<SecurityRequest> {
        if self.input.trim().is_empty() {
            return Err(MpdfuError::usage("choose an input document first"));
        }
        let input = PathBuf::from(self.input.trim());
        let output = optional_path(&self.output);
        match action {
            SecurityAction::Inspect => Ok(SecurityRequest::Permissions {
                input,
                output: None,
                user_password: None,
                owner_password: None,
                permissions: PermissionEdits::new(),
            }),
            SecurityAction::Encrypt => Ok(SecurityRequest::Encrypt {
                input,
                output,
                user_password: optional_password(&self.user_password),
                owner_password: optional_password(&self.owner_password),
                permissions: edits_between(PermissionSet::all(), self.permissions)?,
            }),
            SecurityAction::Update => {
                let base = self.inspected_permissions.ok_or_else(|| {
                    MpdfuError::usage(
                        "inspect the document first so the current permissions are known",
                    )
                })?;
                Ok(SecurityRequest::Permissions {
                    input,
                    output,
                    user_password: optional_password(&self.user_password),
                    owner_password: optional_password(&self.owner_password),
                    permissions: edits_between(base, self.permissions)?,
                })
            }
            SecurityAction::Decrypt => {
                if !self.confirmed {
                    return Err(MpdfuError::usage(
                        "removing protection cannot be undone from the output; confirm it first",
                    ));
                }
                Ok(SecurityRequest::Decrypt { input, output })
            }
        }
    }

    /// Run `action` with `observer`, returning the shared outcome.
    ///
    /// # Errors
    /// See [`execute_request`] and [`SecurityForm::build_request`].
    pub fn run(
        &self,
        action: SecurityAction,
        observer: &mut dyn SecurityProgressObserver,
    ) -> Result<CommandOutcome> {
        let request = self.build_request(action)?;
        execute_request(&request, &self.operation_context(), observer)
    }

    /// Fold an outcome back into the form: an inspection fills the
    /// permission checkboxes with the document's current state.
    pub fn apply_outcome(&mut self, outcome: &CommandOutcome) {
        let Some(data) = outcome.data.as_ref() else {
            return;
        };
        if data["operation"].as_str() == Some("inspect") {
            if let Some(set) = permission_set_from_json(data) {
                self.permissions = set;
                self.inspected_permissions = Some(set);
            }
        }
    }

    /// Protection facts from the last outcome, when it carried them.
    #[must_use]
    pub fn protection_from_outcome(outcome: &CommandOutcome) -> Option<ProtectionSummary> {
        let data = outcome.data.as_ref()?;
        let input = data.get("input_encryption")?;
        let output = data
            .get("output_encryption")
            .filter(|value| !value.is_null());
        Some(ProtectionSummary {
            input_encrypted: input["encrypted"].as_bool().unwrap_or(false),
            input_version: input["version"].as_i64(),
            input_revision: input["revision"].as_i64(),
            output_encrypted: output.and_then(|value| value["encrypted"].as_bool()),
            output_algorithm: output
                .and_then(|value| value["algorithm"].as_str())
                .map(str::to_owned),
        })
    }
}

/// Protection facts extracted from an outcome's JSON data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionSummary {
    /// Whether the input was encrypted.
    pub input_encrypted: bool,
    /// Input encryption dictionary `/V`.
    pub input_version: Option<i64>,
    /// Input encryption dictionary `/R`.
    pub input_revision: Option<i64>,
    /// Whether the output is encrypted (`None` when nothing was written).
    pub output_encrypted: Option<bool>,
    /// Output algorithm name, when encrypted.
    pub output_algorithm: Option<String>,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the standard security handler stores /P in 32 bits; the low bits are the permission bits"
)]
fn permission_raw_bits(raw: i64) -> u32 {
    raw as u32
}

/// Read a permission set out of a result object's `permissions` field.
#[must_use]
pub fn permission_set_from_json(data: &Value) -> Option<PermissionSet> {
    let raw = data.get("permissions")?.get("raw")?.as_i64()?;
    Some(PermissionSet::from_raw_bits(permission_raw_bits(raw)))
}

// ---------------------------------------------------------------------------
// Signing workspace state
// ---------------------------------------------------------------------------

/// One runnable action of the signing workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningAction {
    /// Create one signature.
    Sign,
    /// Verify every signature.
    Verify,
    /// Remove signatures (needs explicit confirmation).
    Clear,
}

/// Editable state of the signing/verification workspace.
///
/// `Debug` redacts every secret; the GUI masks them and never logs them.
// Each flag maps directly to a GUI control.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone)]
pub struct SigningForm {
    /// Input document.
    pub input: String,
    /// Explicit output path (sign/clear).
    pub output: String,
    /// Output directory override.
    pub out_dir: String,
    /// Password of the input document.
    pub current_password: String,
    /// Protected key-store directory.
    pub keystore_dir: String,
    /// Protected key-store passphrase.
    pub keystore_passphrase: String,
    /// Stored certificate label (select/sign/delete).
    pub cert_label: String,
    /// PKCS#12 file to import.
    pub import_pkcs12: String,
    /// PKCS#12 password.
    pub import_password: String,
    /// Generate a self-signed certificate instead of using a stored one.
    pub generate: bool,
    /// Subject common name for generation.
    pub subject_cn: String,
    /// Subject organization.
    pub subject_o: String,
    /// Subject organizational unit.
    pub subject_ou: String,
    /// Subject country.
    pub subject_c: String,
    /// Subject state.
    pub subject_st: String,
    /// Subject locality.
    pub subject_l: String,
    /// Subject email.
    pub subject_email: String,
    /// Validity in days for generation.
    pub validity_days: String,
    /// Key algorithm text (`rsa` or `ecdsa-p256`).
    pub key_algorithm: String,
    /// RSA key size for generation.
    pub key_bits: String,
    /// Draw a visible signature.
    pub visible: bool,
    /// 1-based page.
    pub page: String,
    /// Visible rectangle `X,Y,W,H`.
    pub rect: String,
    /// Reason text.
    pub reason: String,
    /// Location text.
    pub location: String,
    /// Signer display name override.
    pub name: String,
    /// Extra appearance label.
    pub label: String,
    /// Trust anchor file or directory for verification.
    pub trust: String,
    /// Local revocation JSON file.
    pub revocation: String,
    /// Clear every signature.
    pub clear_all: bool,
    /// Comma-separated signature indexes or names to clear.
    pub clear_signatures: String,
    /// Explicit confirmation for clearing.
    pub confirmed_clear: bool,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only, write nothing.
    pub dry_run: bool,
    /// Certificates listed by the last key-store action.
    pub certificates: Vec<CertificateInfo>,
    /// Verification result of the last verify run.
    pub verification: Option<VerificationReport>,
    /// Last management action message.
    pub management_message: Option<String>,
}

impl std::fmt::Debug for SigningForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningForm")
            .field("input", &self.input)
            .field("output", &self.output)
            .field("out_dir", &self.out_dir)
            .field("current_password", &"[redacted]")
            .field("keystore_dir", &self.keystore_dir)
            .field("keystore_passphrase", &"[redacted]")
            .field("cert_label", &self.cert_label)
            .field("import_pkcs12", &self.import_pkcs12)
            .field("import_password", &"[redacted]")
            .field("generate", &self.generate)
            .field("subject_cn", &self.subject_cn)
            .field("visible", &self.visible)
            .field("page", &self.page)
            .field("rect", &self.rect)
            .field("trust", &self.trust)
            .field("revocation", &self.revocation)
            .field("clear_all", &self.clear_all)
            .field("confirmed_clear", &self.confirmed_clear)
            .field("certificates", &self.certificates.len())
            .field("verification", &self.verification.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for SigningForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            out_dir: String::new(),
            current_password: String::new(),
            keystore_dir: String::new(),
            keystore_passphrase: String::new(),
            cert_label: String::new(),
            import_pkcs12: String::new(),
            import_password: String::new(),
            generate: false,
            subject_cn: String::new(),
            subject_o: String::new(),
            subject_ou: String::new(),
            subject_c: String::new(),
            subject_st: String::new(),
            subject_l: String::new(),
            subject_email: String::new(),
            validity_days: "365".to_owned(),
            key_algorithm: "rsa".to_owned(),
            key_bits: "2048".to_owned(),
            visible: true,
            page: "1".to_owned(),
            rect: String::new(),
            reason: String::new(),
            location: String::new(),
            name: String::new(),
            label: String::new(),
            trust: String::new(),
            revocation: String::new(),
            clear_all: true,
            clear_signatures: String::new(),
            confirmed_clear: false,
            overwrite: false,
            dry_run: false,
            certificates: Vec::new(),
            verification: None,
            management_message: None,
        }
    }
}

fn parse_rect_text(text: &str) -> Result<PageBox> {
    let parts: Vec<&str> = text
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() != 4 {
        return Err(MpdfuError::usage(
            "the signature rectangle needs X,Y,WIDTH,HEIGHT",
        ));
    }
    let mut values = [0.0_f64; 4];
    for (slot, part) in values.iter_mut().zip(parts.iter()) {
        *slot = part
            .parse::<f64>()
            .map_err(|_| MpdfuError::usage("the signature rectangle values must be numbers"))?;
    }
    let [x, y, width, height] = values;
    if width <= 0.0 || height <= 0.0 {
        return Err(MpdfuError::usage(
            "the signature rectangle width and height must be positive",
        ));
    }
    Ok(PageBox {
        x1: x,
        y1: y,
        x2: x + width,
        y2: y + height,
    })
}

impl SigningForm {
    /// Shared operation context for a signing run.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: optional_path(&self.out_dir),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            yes: true,
            json: false,
            quiet: false,
            verbose: false,
            deterministic: false,
            password: optional_password(&self.current_password),
        }
    }

    fn store_target(&self) -> Result<KeyStoreTarget> {
        if self.keystore_dir.trim().is_empty() {
            return Err(MpdfuError::usage("choose a key-store directory first"));
        }
        Ok(KeyStoreTarget {
            dir: PathBuf::from(self.keystore_dir.trim()),
            passphrase: Secret::from_text(&self.keystore_passphrase),
        })
    }

    /// Build the request for `action`.
    ///
    /// # Errors
    /// Usage error for missing inputs, certificate choices, or an
    /// unconfirmed clear.
    #[allow(clippy::too_many_lines)] // Builds all three request variants in one place.
    pub fn build_request(&self, action: SigningAction) -> Result<SigningRequest> {
        if self.input.trim().is_empty() {
            return Err(MpdfuError::usage("choose an input document first"));
        }
        let input = PathBuf::from(self.input.trim());
        let output = optional_path(&self.output);
        match action {
            SigningAction::Sign => {
                let store = Some(self.store_target()?);
                let credential = if !self.import_pkcs12.trim().is_empty() {
                    SigningCredential::Pkcs12 {
                        path: PathBuf::from(self.import_pkcs12.trim()),
                        password: Secret::from_text(&self.import_password),
                        label: None,
                        store,
                    }
                } else if self.generate {
                    if self.subject_cn.trim().is_empty() {
                        return Err(MpdfuError::usage("enter a common name for the certificate"));
                    }
                    let target = store
                        .clone()
                        .ok_or_else(|| MpdfuError::usage("choose a key-store directory first"))?;
                    let algorithm =
                        KeyAlgorithm::parse(self.key_algorithm.trim()).unwrap_or(KeyAlgorithm::Rsa);
                    let bits = self.key_bits.trim().parse::<usize>().unwrap_or(2048);
                    let days = self.validity_days.trim().parse::<u32>().unwrap_or(365);
                    let options = self_signed_options(
                        CertificateSubject {
                            common_name: self.subject_cn.trim().to_owned(),
                            organization: non_empty(&self.subject_o),
                            organizational_unit: non_empty(&self.subject_ou),
                            country: non_empty(&self.subject_c),
                            state: non_empty(&self.subject_st),
                            locality: non_empty(&self.subject_l),
                            email: non_empty(&self.subject_email),
                        },
                        Some(days),
                        Some(algorithm),
                        Some(bits),
                        None,
                    );
                    SigningCredential::GenerateSelfSigned {
                        dir: target.dir,
                        passphrase: target.passphrase,
                        options,
                    }
                } else {
                    if self.cert_label.trim().is_empty() {
                        return Err(MpdfuError::usage("choose a stored certificate label"));
                    }
                    let target = store
                        .ok_or_else(|| MpdfuError::usage("choose a key-store directory first"))?;
                    SigningCredential::KeyStore {
                        dir: target.dir,
                        passphrase: target.passphrase,
                        label: self.cert_label.trim().to_owned(),
                    }
                };
                let page = self.page.trim().parse::<u32>().unwrap_or(1);
                let rect = if self.rect.trim().is_empty() {
                    None
                } else {
                    Some(parse_rect_text(&self.rect)?)
                };
                Ok(SigningRequest::Sign(SignRequest {
                    input,
                    output,
                    credential,
                    field_name: None,
                    page,
                    visible: self.visible,
                    rect,
                    name: non_empty(&self.name),
                    reason: non_empty(&self.reason),
                    location: non_empty(&self.location),
                    label: non_empty(&self.label),
                    image: None,
                    signing_time: None,
                }))
            }
            SigningAction::Verify => Ok(SigningRequest::Verify(VerifyRequest {
                input,
                trust: split_paths(&self.trust),
                revocation: optional_path(&self.revocation),
            })),
            SigningAction::Clear => {
                if !self.confirmed_clear {
                    return Err(MpdfuError::usage(
                        "removing signatures cannot be undone from the output; confirm it first",
                    ));
                }
                let selection = if self.clear_all {
                    SignatureSelection::All
                } else {
                    let mut indices = Vec::new();
                    let mut names = Vec::new();
                    for item in self
                        .clear_signatures
                        .split(',')
                        .map(str::trim)
                        .filter(|item| !item.is_empty())
                    {
                        match item.parse::<usize>() {
                            Ok(index) => indices.push(index),
                            Err(_) => names.push(item.to_owned()),
                        }
                    }
                    if indices.is_empty() && names.is_empty() {
                        return Err(MpdfuError::usage(
                            "name at least one signature to clear, or clear all",
                        ));
                    }
                    if !indices.is_empty() && !names.is_empty() {
                        return Err(MpdfuError::usage(
                            "clear signatures by index or by name, not both",
                        ));
                    }
                    if names.is_empty() {
                        SignatureSelection::Indices(indices)
                    } else {
                        SignatureSelection::Names(names)
                    }
                };
                Ok(SigningRequest::Clear(ClearRequest {
                    input,
                    output,
                    selection,
                    confirmed: true,
                }))
            }
        }
    }

    /// Run `action` with `observer`.
    ///
    /// # Errors
    /// See [`execute_signing_request`] and [`SigningForm::build_request`].
    pub fn run(
        &mut self,
        action: SigningAction,
        observer: &mut dyn SecurityProgressObserver,
    ) -> Result<CommandOutcome> {
        let request = self.build_request(action)?;
        execute_signing_request(&request, &self.operation_context(), observer)
    }

    /// Record a verification report produced outside the executor
    /// (for example a negative result the executor reports as an error).
    pub fn set_verification(&mut self, report: VerificationReport) {
        self.verification = Some(report);
    }

    /// List stored certificates into [`SigningForm::certificates`].
    ///
    /// # Errors
    /// Password category for a wrong key-store passphrase.
    pub fn list_certificates(&mut self) -> Result<Vec<CertificateInfo>> {
        let target = self.store_target()?;
        let certificates = crate::signing::list_certificates(&target.dir, &target.passphrase)?;
        self.certificates.clone_from(&certificates);
        self.management_message = Some(format!("{} certificate(s) found", certificates.len()));
        Ok(certificates)
    }

    /// Import a PKCS#12 bundle into the key store.
    ///
    /// # Errors
    /// Password category for wrong passwords; usage for a missing path.
    pub fn import_pkcs12(&mut self) -> Result<CertificateInfo> {
        let target = self.store_target()?;
        if self.import_pkcs12.trim().is_empty() {
            return Err(MpdfuError::usage("choose a PKCS#12 file to import"));
        }
        let material = crate::certificate::load_pkcs12(
            &PathBuf::from(self.import_pkcs12.trim()),
            &Secret::from_text(&self.import_password),
            None,
        )?;
        let store = CertificateStore::new(target.dir, &target.passphrase);
        let info = store.save(&material)?;
        self.cert_label.clone_from(&info.label);
        self.management_message = Some(format!("imported '{}'", info.label));
        Ok(info)
    }

    /// Generate a self-signed certificate into the key store.
    ///
    /// # Errors
    /// Usage category for missing subject fields; password category for
    /// a wrong key-store passphrase.
    pub fn generate_certificate(&mut self) -> Result<CertificateInfo> {
        let target = self.store_target()?;
        if self.subject_cn.trim().is_empty() {
            return Err(MpdfuError::usage("enter a common name for the certificate"));
        }
        let algorithm = KeyAlgorithm::parse(self.key_algorithm.trim()).unwrap_or(KeyAlgorithm::Rsa);
        let bits = self.key_bits.trim().parse::<usize>().unwrap_or(2048);
        let days = self.validity_days.trim().parse::<u32>().unwrap_or(365);
        let options = self_signed_options(
            CertificateSubject {
                common_name: self.subject_cn.trim().to_owned(),
                organization: non_empty(&self.subject_o),
                organizational_unit: non_empty(&self.subject_ou),
                country: non_empty(&self.subject_c),
                state: non_empty(&self.subject_st),
                locality: non_empty(&self.subject_l),
                email: non_empty(&self.subject_email),
            },
            Some(days),
            Some(algorithm),
            Some(bits),
            None,
        );
        let material = crate::certificate::generate_self_signed(&options)?;
        let store = CertificateStore::new(target.dir, &target.passphrase);
        let info = store.save(&material)?;
        self.cert_label.clone_from(&info.label);
        self.management_message = Some(format!("generated '{}'", info.label));
        Ok(info)
    }

    /// Delete the selected stored certificate.
    ///
    /// # Errors
    /// Usage category for a missing label; password category for a wrong
    /// key-store passphrase.
    pub fn delete_certificate(&mut self) -> Result<()> {
        let target = self.store_target()?;
        if self.cert_label.trim().is_empty() {
            return Err(MpdfuError::usage("choose a stored certificate label"));
        }
        crate::signing::delete_certificate(
            &target.dir,
            &target.passphrase,
            self.cert_label.trim(),
        )?;
        self.certificates
            .retain(|info| info.label != self.cert_label.trim());
        self.management_message = Some(format!("deleted '{}'", self.cert_label.trim()));
        Ok(())
    }
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn split_paths(text: &str) -> Vec<PathBuf> {
    text.split([';', '\n'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(PathBuf::from)
        .collect()
}
