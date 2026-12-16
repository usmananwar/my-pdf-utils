//! Frontend-neutral GUI state for the security screen.
//!
//! [`SecurityForm`] holds exactly what the screen edits, turns it into a
//! [`SecurityRequest`], and runs it through the same [`execute_request`]
//! the CLI uses. The screen adds widgets, the job manager, and bundle
//! strings; nothing here renders.

use std::path::PathBuf;

use mpdfu_engine::{Permission, PermissionSet};
use mpdfu_runtime::command::{CommandOutcome, OperationContext};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, Result};
use serde_json::Value;

use crate::encryption::{
    PermissionEdits, SecurityProgressObserver, SecurityRequest, execute_request,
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
