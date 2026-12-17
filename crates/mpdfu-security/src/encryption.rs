//! Shared encryption and permission operations for the CLI and the GUI.
//!
//! One [`SecurityRequest`] describes what the user asked for; the same
//! [`execute_request`] runs it for both frontends, so a command and a GUI
//! action with equal settings produce equal documents. Passwords travel as
//! [`Secret`] values (zeroized on drop, redacted in debug output) and are
//! never written to logs, reports, JSON results, or error text.
//!
//! The PDF work itself lives in `mpdfu-engine`: opening (with the current
//! password), AES-256 encryption writing, and permission inspection. This
//! module adds the user-facing policy: password fallbacks, permission
//! edits, output planning, dry-run, collision handling, and result data.
//!
//! Password rules (documented in `docs/encryption.md`):
//!
//! - An omitted new user password reuses the current password when the
//!   input was protected, and is empty otherwise.
//! - An omitted new owner password follows the user password.
//! - An empty owner password falls back to the user password in the
//!   engine, so a document can always be opened and unprotected.
//! - `encrypt` requires at least one non-empty password or at least one
//!   restriction; otherwise the output would restrict nothing.

use std::path::PathBuf;

use mpdfu_engine::{
    Document, EncryptionInfo, EncryptionWriteOptions, PdfEngine, Permission, PermissionSet,
};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::command::{CommandOutcome, OperationContext};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{MpdfuError, Result};
use serde_json::{Value, json};

/// One document-modifying or inspecting security request.
#[derive(Debug, Clone)]
pub enum SecurityRequest {
    /// Re-encrypt with new passwords and/or permissions.
    Encrypt {
        /// Input document.
        input: PathBuf,
        /// Explicit output path (`--out`); the naming policy applies when
        /// absent.
        output: Option<PathBuf>,
        /// New open (user) password.
        user_password: Option<Secret>,
        /// New owner password.
        owner_password: Option<Secret>,
        /// Permission changes applied to the all-allowed base set.
        permissions: PermissionEdits,
    },
    /// Remove encryption and permissions.
    Decrypt {
        /// Input document.
        input: PathBuf,
        /// Explicit output path (`--out`).
        output: Option<PathBuf>,
    },
    /// Inspect or update the permissions of an encrypted document.
    Permissions {
        /// Input document.
        input: PathBuf,
        /// Explicit output path (`--out`).
        output: Option<PathBuf>,
        /// New open (user) password.
        user_password: Option<Secret>,
        /// New owner password.
        owner_password: Option<Secret>,
        /// Permission changes applied to the current set; empty means
        /// inspect only.
        permissions: PermissionEdits,
    },
}

impl SecurityRequest {
    /// Stable verb name of the request (`encrypt`, `decrypt`,
    /// `permissions`, or `inspect` for a permission report).
    #[must_use]
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Encrypt { .. } => "encrypt",
            Self::Decrypt { .. } => "decrypt",
            Self::Permissions { permissions, .. } => {
                if permissions.is_empty() {
                    "inspect"
                } else {
                    "permissions"
                }
            }
        }
    }

    /// Input path of the request.
    #[must_use]
    pub fn input(&self) -> &std::path::Path {
        match self {
            Self::Encrypt { input, .. }
            | Self::Decrypt { input, .. }
            | Self::Permissions { input, .. } => input,
        }
    }
}

/// Ordered permission changes: each entry grants or withholds one
/// permission. Conflicting entries for the same permission are rejected
/// when recorded, so the order never matters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionEdits {
    entries: Vec<(Permission, bool)>,
}

impl PermissionEdits {
    /// No changes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one change.
    ///
    /// # Errors
    /// Usage error when the same permission is already recorded with the
    /// opposite value.
    pub fn set(&mut self, permission: Permission, allowed: bool) -> Result<()> {
        if let Some((_, existing)) = self.entries.iter().find(|(entry, _)| *entry == permission) {
            if *existing != allowed {
                return Err(MpdfuError::usage(format!(
                    "conflicting flags for permission '{}': it cannot be both allowed and denied",
                    permission.as_str()
                )));
            }
            return Ok(());
        }
        self.entries.push((permission, allowed));
        Ok(())
    }

    /// Apply the changes to `base`.
    #[must_use]
    pub fn apply(&self, base: PermissionSet) -> PermissionSet {
        let mut set = base;
        for (permission, allowed) in &self.entries {
            set = set.with(*permission, *allowed);
        }
        set
    }

    /// Whether no change was recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Recorded changes in insertion order.
    #[must_use]
    pub fn entries(&self) -> &[(Permission, bool)] {
        &self.entries
    }
}

/// Receives coarse progress and cancellation from a running request.
pub trait SecurityProgressObserver {
    /// Report progress: `done` of `total` steps finished.
    fn progress(&mut self, done: u32, total: u32, message: &str);
    /// Whether the user asked to cancel; checked between bounded steps.
    fn is_cancelled(&self) -> bool;
}

/// Observer for callers without progress UI (the CLI).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopObserver;

impl SecurityProgressObserver for NoopObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Number of progress steps in one request: open, prepare, write.
const TOTAL_STEPS: u32 = 3;

fn cancelled() -> MpdfuError {
    MpdfuError::cancelled("the security operation was cancelled")
}

fn check_cancelled(observer: &dyn SecurityProgressObserver) -> Result<()> {
    if observer.is_cancelled() {
        return Err(cancelled());
    }
    Ok(())
}

/// Open `path` with the context password.
///
/// The engine owns password verification: a protected input without a
/// password returns the password-required error (exit 4) and a wrong one
/// the password-incorrect error (exit 4). No attempt loop and no
/// fallback guessing happens here.
fn open_input(path: &std::path::Path, context: &OperationContext) -> Result<Document> {
    let password = context.password_text();
    PdfEngine::new().open(path, password.as_deref())
}

/// Write options mirroring the context's overwrite flag.
fn write_options(context: &OperationContext) -> WriteOptions {
    if context.overwrite {
        WriteOptions::new().overwrite()
    } else {
        WriteOptions::new()
    }
}

/// Plan the output path for `input`, honouring `--out`, `--out-dir`, the
/// collision policy, and the never-modify-an-input rule.
fn plan_output(
    context: &OperationContext,
    input: &std::path::Path,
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

/// Permission set as a named JSON object plus the raw `/P` integer.
fn permissions_json(set: PermissionSet) -> Value {
    let mut object = serde_json::Map::new();
    for permission in Permission::ALL {
        object.insert(
            permission.as_str().to_owned(),
            Value::Bool(set.allows(permission)),
        );
    }
    object.insert("raw".to_owned(), json!(set.raw_signed()));
    Value::Object(object)
}

/// Encryption facts as JSON (never any key or password material).
fn encryption_json(info: &EncryptionInfo) -> Value {
    json!({
        "encrypted": info.encrypted,
        "version": info.version,
        "revision": info.revision,
        "key_length_bits": info.key_length_bits,
    })
}

const SUMMARY_ALLOWED: [Permission; 8] = Permission::ALL;

fn permissions_summary(set: PermissionSet) -> String {
    let granted: Vec<&str> = SUMMARY_ALLOWED
        .into_iter()
        .filter(|permission| set.allows(*permission))
        .map(Permission::as_str)
        .collect();
    if granted.is_empty() {
        "none".to_owned()
    } else {
        granted.join(", ")
    }
}

fn base_data(
    request: &SecurityRequest,
    input_encryption: &EncryptionInfo,
) -> serde_json::Map<String, Value> {
    let mut data = serde_json::Map::new();
    data.insert("operation".to_owned(), json!(request.operation()));
    data.insert(
        "input".to_owned(),
        json!(request.input().display().to_string()),
    );
    data.insert("output".to_owned(), Value::Null);
    data.insert(
        "input_encryption".to_owned(),
        encryption_json(input_encryption),
    );
    data.insert("output_encryption".to_owned(), Value::Null);
    data.insert("permissions".to_owned(), Value::Null);
    data.insert("permissions_changed".to_owned(), json!(false));
    data.insert("user_password_changed".to_owned(), json!(false));
    data.insert("owner_password_changed".to_owned(), json!(false));
    data
}

/// Execute one security request.
///
/// All file writes go through the engine's atomic-write path, so a
/// failure or cancellation leaves no partial output and no temporary
/// file behind; the input document is never modified.
///
/// # Errors
/// - Usage (exit 2): bad flag combination, missing required password
///   choice, `permissions` on an unencrypted input, `decrypt` on an
///   unencrypted input, or a pointless `encrypt`.
/// - Input unavailable (exit 3): missing/unreadable input.
/// - Password (exit 4): required or incorrect current password.
/// - Unsupported (exit 5): malformed or unsupported input.
/// - Output collision (exit 6): existing target without overwrite.
/// - Cancelled (exit 8): the observer requested cancellation.
/// - Internal (exit 9): an unexpected engine/runtime failure.
#[allow(
    clippy::too_many_lines,
    reason = "one linear arm per security request kind, each a full plan/execute/report flow"
)]
pub fn execute_request(
    request: &SecurityRequest,
    context: &OperationContext,
    observer: &mut dyn SecurityProgressObserver,
) -> Result<CommandOutcome> {
    match request {
        SecurityRequest::Encrypt {
            input,
            output,
            user_password,
            owner_password,
            permissions,
        } => {
            check_cancelled(observer)?;
            let mut document = open_input(input, context)?;
            let input_info = document.inspect().encryption;
            observer.progress(1, TOTAL_STEPS, "opened the input document");
            check_cancelled(observer)?;

            let current = context.password.clone();
            let user = resolve_password(user_password.as_ref(), current.clone())
                .unwrap_or_else(|| Secret::from_text(""));
            let owner = resolve_password(owner_password.as_ref(), Some(user.clone()))
                .unwrap_or_else(|| user.clone());
            let target = permissions.apply(PermissionSet::all());

            if user.expose().is_empty() && owner.expose().is_empty() && target.is_unrestricted() {
                return Err(MpdfuError::usage(
                    "encrypt would neither require a password nor restrict anything; \
                     pass --user-password, --owner-password, or at least one --deny-* flag",
                ));
            }

            let planned = plan_output(context, input, output.as_ref(), Operation::Encrypt)?;
            let encryption =
                EncryptionWriteOptions::new(user.clone(), owner.clone()).permissions(target);
            let summary = if context.dry_run {
                None
            } else {
                Some(document.save_encrypted_as(&planned, &encryption, &write_options(context))?)
            };
            observer.progress(2, TOTAL_STEPS, "prepared the encrypted output");
            check_cancelled(observer)?;
            observer.progress(3, TOTAL_STEPS, "wrote the encrypted output");

            let mut data = base_data(request, &input_info);
            data.insert("output".to_owned(), json!(planned.display().to_string()));
            data.insert(
                "output_encryption".to_owned(),
                json!({
                    "encrypted": true,
                    "algorithm": "aes-256",
                    "version": 5,
                    "revision": 6,
                    "permissions": permissions_json(target),
                }),
            );
            data.insert("permissions".to_owned(), permissions_json(target));
            data.insert(
                "user_password_changed".to_owned(),
                json!(!user.expose().is_empty()),
            );
            data.insert("owner_password_changed".to_owned(), json!(true));

            let mut warnings = Vec::new();
            if let Some(summary) = &summary {
                warnings.extend(summary.warnings.iter().cloned());
            }
            let mut outcome = CommandOutcome::new(if context.dry_run {
                format!(
                    "Would encrypt '{}' to '{}' (AES-256)",
                    input.display(),
                    planned.display()
                )
            } else {
                format!(
                    "Encrypted '{}' to '{}' (AES-256)",
                    input.display(),
                    planned.display()
                )
            })
            .inputs(vec![input.clone()])
            .outputs(vec![planned.clone()])
            .detail(format!(
                "{}: {}\nOutput: {}\nPermissions: {}\n{}",
                if context.dry_run { "Plan" } else { "Encrypted" },
                input.display(),
                planned.display(),
                permissions_summary(target),
                if context.dry_run {
                    "Dry run: nothing was written."
                } else {
                    "AES-256 (PDF 2.0 security handler, revision 6)."
                }
            ))
            .data(Value::Object(data));
            for warning in warnings {
                outcome = outcome.warning(warning);
            }
            Ok(outcome)
        }
        SecurityRequest::Decrypt { input, output } => {
            check_cancelled(observer)?;
            let mut document = open_input(input, context)?;
            let input_info = document.inspect().encryption;
            if !document.was_encrypted() {
                return Err(MpdfuError::usage(
                    "the document is not encrypted; there is nothing to decrypt",
                ));
            }
            observer.progress(1, TOTAL_STEPS, "opened the input document");
            check_cancelled(observer)?;

            let planned = plan_output(context, input, output.as_ref(), Operation::Decrypt)?;
            let summary = if context.dry_run {
                None
            } else {
                Some(document.save_as(&planned, &write_options(context))?)
            };
            observer.progress(2, TOTAL_STEPS, "prepared the decrypted output");
            check_cancelled(observer)?;
            observer.progress(3, TOTAL_STEPS, "wrote the decrypted output");

            let mut data = base_data(request, &input_info);
            data.insert("output".to_owned(), json!(planned.display().to_string()));
            data.insert(
                "output_encryption".to_owned(),
                json!({ "encrypted": false }),
            );
            let mut warnings = summary.map(|summary| summary.warnings).unwrap_or_default();
            warnings.push(
                "the output is a plaintext PDF; store it somewhere you trust and delete it when done"
                    .to_owned(),
            );
            let mut outcome = CommandOutcome::new(if context.dry_run {
                format!(
                    "Would remove encryption from '{}' into '{}'",
                    input.display(),
                    planned.display()
                )
            } else {
                format!(
                    "Removed encryption from '{}' into '{}'",
                    input.display(),
                    planned.display()
                )
            })
            .inputs(vec![input.clone()])
            .outputs(vec![planned.clone()])
            .detail(format!(
                "{}: {}\nOutput: {}\nThe output opens without a password and carries no permission restrictions.",
                if context.dry_run { "Plan" } else { "Decrypted" },
                input.display(),
                planned.display()
            ))
            .data(Value::Object(data));
            for warning in warnings {
                outcome = outcome.warning(warning);
            }
            Ok(outcome)
        }
        SecurityRequest::Permissions {
            input,
            output,
            user_password,
            owner_password,
            permissions,
        } => {
            check_cancelled(observer)?;
            let mut document = open_input(input, context)?;
            let input_info = document.inspect().encryption;
            if !document.was_encrypted() {
                return Err(MpdfuError::usage(
                    "the document is not encrypted; use 'mpdfu encrypt' to add passwords and permissions",
                ));
            }
            let current_permissions = document
                .encryption_permissions()
                .unwrap_or_else(PermissionSet::all);
            observer.progress(1, TOTAL_STEPS, "opened the input document");
            check_cancelled(observer)?;

            if permissions.is_empty() {
                let mut data = base_data(request, &input_info);
                data.insert(
                    "permissions".to_owned(),
                    permissions_json(current_permissions),
                );
                return Ok(CommandOutcome::new(format!(
                    "'{}' is encrypted (V{} R{}); permissions: {}",
                    input.display(),
                    input_info.version.unwrap_or(0),
                    input_info.revision.unwrap_or(0),
                    permissions_summary(current_permissions)
                ))
                .inputs(vec![input.clone()])
                .detail(format!(
                    "Encrypted: {}\nVersion: {}\nRevision: {}\nPermissions: {}",
                    input.display(),
                    input_info
                        .version
                        .map_or_else(|| "unknown".to_owned(), |v| v.to_string()),
                    input_info
                        .revision
                        .map_or_else(|| "unknown".to_owned(), |r| r.to_string()),
                    permissions_summary(current_permissions)
                ))
                .data(Value::Object(data)));
            }

            let target = permissions.apply(current_permissions);
            let current = context.password.clone();
            let user = resolve_password(user_password.as_ref(), current.clone())
                .unwrap_or_else(|| Secret::from_text(""));
            let owner = resolve_password(owner_password.as_ref(), Some(user.clone()))
                .unwrap_or_else(|| user.clone());
            let planned = plan_output(context, input, output.as_ref(), Operation::Permissions)?;
            let encryption =
                EncryptionWriteOptions::new(user.clone(), owner.clone()).permissions(target);
            let summary = if context.dry_run {
                None
            } else {
                Some(document.save_encrypted_as(&planned, &encryption, &write_options(context))?)
            };
            observer.progress(2, TOTAL_STEPS, "prepared the updated permissions");
            check_cancelled(observer)?;
            observer.progress(3, TOTAL_STEPS, "wrote the updated permissions");

            let mut data = base_data(request, &input_info);
            data.insert("output".to_owned(), json!(planned.display().to_string()));
            data.insert(
                "output_encryption".to_owned(),
                json!({
                    "encrypted": true,
                    "algorithm": "aes-256",
                    "version": 5,
                    "revision": 6,
                    "permissions": permissions_json(target),
                }),
            );
            data.insert("permissions".to_owned(), permissions_json(target));
            data.insert(
                "permissions_changed".to_owned(),
                json!(target != current_permissions),
            );
            data.insert(
                "user_password_changed".to_owned(),
                json!(!user.expose().is_empty()),
            );
            data.insert("owner_password_changed".to_owned(), json!(true));

            let mut warnings = summary
                .as_ref()
                .map(|summary| summary.warnings.clone())
                .unwrap_or_default();
            if target == current_permissions {
                warnings.push("the requested permissions match the current ones".to_owned());
            }
            let mut outcome = CommandOutcome::new(if context.dry_run {
                format!(
                    "Would update permissions of '{}' into '{}'",
                    input.display(),
                    planned.display()
                )
            } else {
                format!(
                    "Updated permissions of '{}' into '{}'",
                    input.display(),
                    planned.display()
                )
            })
            .inputs(vec![input.clone()])
            .outputs(vec![planned.clone()])
            .detail(format!(
                "{}: {}\nOutput: {}\nPermissions: {}",
                if context.dry_run {
                    "Plan"
                } else {
                    "Re-encrypted"
                },
                input.display(),
                planned.display(),
                permissions_summary(target)
            ))
            .data(Value::Object(data));
            for warning in warnings {
                outcome = outcome.warning(warning);
            }
            Ok(outcome)
        }
    }
}

/// First supplied password wins; `None` when neither is present.
fn resolve_password(explicit: Option<&Secret>, fallback: Option<Secret>) -> Option<Secret> {
    explicit.cloned().or(fallback)
}

#[cfg(test)]
mod tests {
    use super::{PermissionEdits, permissions_json, permissions_summary};
    use mpdfu_engine::{Permission, PermissionSet};

    #[test]
    fn edits_apply_in_any_order_and_reject_conflicts() {
        let mut edits = PermissionEdits::new();
        assert!(edits.is_empty());
        assert!(edits.set(Permission::Copy, false).is_ok());
        assert!(edits.set(Permission::Print, false).is_ok());
        // Repeating the same value is fine; the opposite is a usage error.
        assert!(edits.set(Permission::Copy, false).is_ok());
        let conflict = edits.set(Permission::Copy, true);
        assert!(conflict.is_err());
        if let Err(err) = conflict {
            assert_eq!(err.exit_code(), 2);
            assert!(!err.to_string().contains("password"));
        }
        let applied = edits.apply(PermissionSet::all());
        assert!(!applied.allows(Permission::Copy));
        assert!(!applied.allows(Permission::Print));
        assert!(applied.allows(Permission::Modify));
        assert_eq!(edits.entries().len(), 2);
    }

    #[test]
    fn permission_json_and_summary_are_stable() {
        let set = PermissionSet::all().with(Permission::Copy, false);
        let value = permissions_json(set);
        assert_eq!(value["copy"], false);
        assert_eq!(value["print"], true);
        assert_eq!(value["raw"], set.raw_signed());
        assert!(permissions_summary(set).contains("print"));
        assert!(!permissions_summary(set).contains("copy"));
        assert_eq!(permissions_summary(PermissionSet::none()), "none");
    }
}
