//! End-to-end security operation tests: encrypt, permissions, decrypt.
//!
//! Every fixture is generated at test time in an isolated temporary
//! directory. Assertions are ground truth: outputs are reopened through
//! the engine with the right and wrong passwords, permission bits are
//! read back from the encryption state, and secret sentinels are swept
//! from results, errors, files, and temporary directories.

use std::path::{Path, PathBuf};

use mpdfu_engine::{Document, EncryptionWriteOptions, PdfEngine, Permission, PermissionSet};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::command::CommandOutcome;
use mpdfu_runtime::error::PasswordReason;
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, MpdfuError, OperationContext, Result};
use mpdfu_security::cli;
use mpdfu_security::encryption::SecurityProgressObserver;

const USER: &str = "user-open-sentinel";
const OWNER: &str = "owner-full-sentinel";
const WRONG: &str = "wrong-password-sentinel";

type TestResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Minimal one-page PDF with recognisable page text.
fn raw_pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 50 700 Td (encryption fixture page) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> >>".to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            content
        ),
    ];
    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, body).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn write_plain(dir: &Path) -> TestResult<PathBuf> {
    let path = dir.join("plain.pdf");
    std::fs::write(&path, raw_pdf())?;
    Ok(path)
}

/// Encrypt `input` through the engine and return the output path.
fn encrypt_fixture(
    input: &Path,
    output: &Path,
    user: &str,
    owner: &str,
    permissions: PermissionSet,
) -> TestResult<PathBuf> {
    let mut document = Document::open(input, None)?;
    let options = EncryptionWriteOptions::new(Secret::from_text(user), Secret::from_text(owner))
        .permissions(permissions);
    document.save_encrypted_as(output, &options, &WriteOptions::new())?;
    Ok(output.to_path_buf())
}

fn context(password: Option<&str>) -> OperationContext {
    let mut context = OperationContext::new();
    context.password = password.map(Secret::from_text);
    context
}

fn run(verb: &str, args: &[&str], password: Option<&str>) -> Result<CommandOutcome> {
    cli::dispatch(&CommandInvocation::new(
        verb,
        args.iter().map(|arg| (*arg).to_owned()).collect(),
        context(password),
    ))
}

fn run_with(verb: &str, args: &[&str], context: OperationContext) -> Result<CommandOutcome> {
    cli::dispatch(&CommandInvocation::new(
        verb,
        args.iter().map(|arg| (*arg).to_owned()).collect(),
        context,
    ))
}

fn password_reason(err: &MpdfuError) -> Option<PasswordReason> {
    match err {
        MpdfuError::Password { reason, .. } => Some(*reason),
        _ => None,
    }
}

fn expect_err(result: Result<CommandOutcome>) -> MpdfuError {
    match result {
        Ok(_) => MpdfuError::internal("operation unexpectedly succeeded"),
        Err(err) => err,
    }
}

#[test]
fn encrypt_plain_input_writes_aes256_and_reopens() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let outcome = run(
        "encrypt",
        &[
            input.to_str().unwrap_or_default(),
            "--user-password",
            USER,
            "--owner-password",
            OWNER,
        ],
        None,
    )?;
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("plain-encrypt.pdf"),
        "default naming policy"
    );
    let data = outcome.data.as_ref().ok_or("no data")?;
    assert_eq!(data["operation"], "encrypt");
    assert_eq!(data["output_encryption"]["algorithm"], "aes-256");
    assert_eq!(data["output_encryption"]["version"], 5);
    assert_eq!(data["output_encryption"]["revision"], 6);

    let engine = PdfEngine::new();
    for password in [USER, OWNER] {
        let reopened = engine.open(&output, Some(password))?;
        assert_eq!(reopened.page_count(), 1);
        let info = reopened.inspect();
        assert_eq!(info.encryption.version, Some(5));
        assert_eq!(info.encryption.revision, Some(6));
    }
    let wrong = expect_err(
        engine
            .open(&output, Some(WRONG))
            .map(|_| CommandOutcome::new("opened")),
    );
    assert_eq!(wrong.exit_code(), 4);
    assert_eq!(password_reason(&wrong), Some(PasswordReason::Incorrect));
    let missing = expect_err(
        engine
            .open(&output, None)
            .map(|_| CommandOutcome::new("opened")),
    );
    assert_eq!(missing.exit_code(), 4);
    assert_eq!(password_reason(&missing), Some(PasswordReason::Required));

    // The plaintext page text must not survive in the encrypted file.
    let bytes = std::fs::read(&output)?;
    assert!(
        !bytes
            .windows(b"encryption fixture page".len())
            .any(|window| window == b"encryption fixture page"),
        "page text leaked in plaintext"
    );
    Ok(())
}

#[test]
fn encrypt_already_encrypted_input_changes_passwords() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let first = encrypt_fixture(
        &input,
        &dir.path().join("first.pdf"),
        USER,
        OWNER,
        PermissionSet::all(),
    )?;
    let second = dir.path().join("second.pdf");
    let outcome = run(
        "encrypt",
        &[
            first.to_str().unwrap_or_default(),
            "--out",
            second.to_str().unwrap_or_default(),
            "--user-password",
            "second-user",
            "--owner-password",
            "second-owner",
        ],
        Some(USER),
    )?;
    assert_eq!(outcome.outputs, vec![second.clone()]);
    let engine = PdfEngine::new();
    assert!(engine.open(&first, Some(USER)).is_ok());
    assert!(engine.open(&second, Some("second-user")).is_ok());
    assert!(engine.open(&second, Some("second-owner")).is_ok());
    let old = expect_err(
        engine
            .open(&second, Some(USER))
            .map(|_| CommandOutcome::new("opened")),
    );
    assert_eq!(old.exit_code(), 4);
    Ok(())
}

#[test]
fn every_permission_flag_is_reflected_structurally() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let engine = PdfEngine::new();
    for permission in Permission::ALL {
        if permission == Permission::Accessibility {
            continue; // always kept allowed by the engine
        }
        let flag = format!("--deny-{}", permission.as_str());
        let output = dir
            .path()
            .join(format!("denied-{}.pdf", permission.as_str()));
        run(
            "encrypt",
            &[
                input.to_str().unwrap_or_default(),
                "--out",
                output.to_str().unwrap_or_default(),
                "--user-password",
                USER,
                "--owner-password",
                OWNER,
                &flag,
            ],
            None,
        )?;
        let reopened = engine.open(&output, Some(USER))?;
        let read_back = reopened
            .encryption_permissions()
            .ok_or("permissions missing")?;
        assert!(
            !read_back.allows(permission),
            "{flag} must clear {permission:?}"
        );
        for other in Permission::ALL {
            if other != permission {
                assert!(read_back.allows(other), "{flag} must not clear {other:?}");
            }
        }
        // The source stays untouched.
        assert_eq!(std::fs::read(&input)?, raw_pdf());
    }
    Ok(())
}

#[test]
fn permissions_inspects_then_updates() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let protected = encrypt_fixture(
        &input,
        &dir.path().join("protected.pdf"),
        USER,
        OWNER,
        PermissionSet::all()
            .with(Permission::Copy, false)
            .with(Permission::Modify, false),
    )?;

    // Inspection: no output, current bits reported.
    let inspected = run(
        "permissions",
        &[protected.to_str().unwrap_or_default()],
        Some(USER),
    )?;
    assert!(inspected.outputs.is_empty(), "inspection writes nothing");
    let data = inspected.data.as_ref().ok_or("no data")?;
    assert_eq!(data["operation"], "inspect");
    assert_eq!(data["permissions"]["copy"], false);
    assert_eq!(data["permissions"]["modify"], false);
    assert_eq!(data["permissions"]["print"], true);

    // Update: allow copy, still deny modify, deny assembly.
    let updated = run(
        "permissions",
        &[
            protected.to_str().unwrap_or_default(),
            "--allow-copy",
            "--deny-assemble",
        ],
        Some(USER),
    )?;
    let output = updated.outputs.first().cloned().ok_or("no output")?;
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("protected-permissions.pdf")
    );
    let reopened = PdfEngine::new().open(&output, Some(USER))?;
    let read_back = reopened
        .encryption_permissions()
        .ok_or("permissions missing")?;
    assert!(read_back.allows(Permission::Copy));
    assert!(!read_back.allows(Permission::Modify), "untouched flag kept");
    assert!(!read_back.allows(Permission::Assemble));
    assert!(read_back.allows(Permission::Print));
    Ok(())
}

#[test]
fn permissions_on_unencrypted_input_is_a_usage_error() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let err = expect_err(run(
        "permissions",
        &[input.to_str().unwrap_or_default()],
        None,
    ));
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("encrypt"));
    Ok(())
}

#[test]
fn decrypt_removes_password_and_permissions() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let protected = encrypt_fixture(
        &input,
        &dir.path().join("protected.pdf"),
        USER,
        OWNER,
        PermissionSet::none(),
    )?;
    let outcome = run(
        "decrypt",
        &[protected.to_str().unwrap_or_default()],
        Some(USER),
    )?;
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("protected-decrypt.pdf")
    );
    let engine = PdfEngine::new();
    let reopened = engine.open(&output, None)?;
    assert!(!reopened.inspect().encryption.encrypted);
    assert_eq!(reopened.encryption_permissions(), None);
    assert_eq!(reopened.page_count(), 1);
    let data = outcome.data.as_ref().ok_or("no data")?;
    assert_eq!(data["output_encryption"]["encrypted"], false);
    Ok(())
}

#[test]
fn decrypt_unencrypted_input_is_a_usage_error() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let err = expect_err(run("decrypt", &[input.to_str().unwrap_or_default()], None));
    assert_eq!(err.exit_code(), 2);
    Ok(())
}

#[test]
fn wrong_missing_and_unknown_passwords_are_refused_without_leaking() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let protected = encrypt_fixture(
        &input,
        &dir.path().join("protected.pdf"),
        USER,
        OWNER,
        PermissionSet::all(),
    )?;
    for (password, expected) in [
        (Some(WRONG), PasswordReason::Incorrect),
        (None, PasswordReason::Required),
    ] {
        let err = expect_err(run(
            "permissions",
            &[protected.to_str().unwrap_or_default()],
            password,
        ));
        assert_eq!(err.exit_code(), 4);
        assert_eq!(password_reason(&err), Some(expected));
        let rendered = format!("{err} {err:?}");
        for secret in [USER, OWNER, WRONG] {
            assert!(!rendered.contains(secret), "secret leaked: {rendered}");
        }
    }
    // No output was produced next to the input.
    let mut entries: Vec<String> = std::fs::read_dir(dir.path())?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["plain.pdf", "protected.pdf"]);
    Ok(())
}

#[test]
fn secret_sentinels_never_reach_results_files_or_temp_dirs() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let outcome = run(
        "encrypt",
        &[
            input.to_str().unwrap_or_default(),
            "--user-password",
            USER,
            "--owner-password",
            OWNER,
            "--deny-copy",
        ],
        None,
    )?;
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    let rendered = format!(
        "{outcome:?} {} {} {:?} {:?}",
        outcome.summary, outcome.detail, outcome.warnings, outcome.data
    );
    for secret in [USER, OWNER] {
        assert!(!rendered.contains(secret), "secret in outcome");
    }
    // Output bytes are ciphertext: no password appears literally.
    let bytes = std::fs::read(&output)?;
    for secret in [USER, OWNER] {
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "secret in output bytes"
        );
    }
    // Nothing but the input and the output remains in the directory.
    let mut entries: Vec<String> = std::fs::read_dir(dir.path())?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["plain-encrypt.pdf", "plain.pdf"]);

    // Error path with a wrong password also stays clean.
    let err = expect_err(run(
        "decrypt",
        &[output.to_str().unwrap_or_default()],
        Some(WRONG),
    ));
    let rendered = format!("{err} {err:?}");
    for secret in [USER, OWNER, WRONG] {
        assert!(!rendered.contains(secret));
    }
    Ok(())
}

#[test]
fn dry_run_plans_without_writing() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let mut context = OperationContext::new();
    context.dry_run = true;
    let outcome = run_with(
        "encrypt",
        &[input.to_str().unwrap_or_default(), "--user-password", USER],
        context,
    )?;
    let planned = outcome.outputs.first().cloned().ok_or("no plan")?;
    assert!(!planned.exists(), "dry run must write nothing");
    Ok(())
}

#[test]
fn collision_needs_overwrite_and_yes_does_not_bypass_it() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let output = dir.path().join("plain-encrypt.pdf");
    std::fs::write(&output, b"existing bytes")?;
    let mut context = OperationContext::new();
    context.yes = true;
    let err = expect_err(run_with(
        "encrypt",
        &[input.to_str().unwrap_or_default(), "--user-password", USER],
        context,
    ));
    assert_eq!(err.exit_code(), 6);
    assert_eq!(std::fs::read(&output)?, b"existing bytes");
    let mut context = OperationContext::new();
    context.overwrite = true;
    run_with(
        "encrypt",
        &[input.to_str().unwrap_or_default(), "--user-password", USER],
        context,
    )?;
    assert_ne!(std::fs::read(&output)?, b"existing bytes");
    Ok(())
}

#[test]
fn output_equal_to_input_is_refused_even_with_overwrite_and_yes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let before = std::fs::read(&input)?;
    let mut context = OperationContext::new();
    context.overwrite = true;
    context.yes = true;
    let err = expect_err(run_with(
        "encrypt",
        &[
            input.to_str().unwrap_or_default(),
            "--out",
            input.to_str().unwrap_or_default(),
            "--user-password",
            USER,
        ],
        context,
    ));
    assert_eq!(err.exit_code(), 2);
    assert_eq!(std::fs::read(&input)?, before);
    Ok(())
}

#[test]
fn out_dir_relocates_outputs() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let out_dir = dir.path().join("out");
    std::fs::create_dir(&out_dir)?;
    let mut context = OperationContext::new();
    context.out_dir = Some(out_dir.clone());
    let outcome = run_with(
        "encrypt",
        &[input.to_str().unwrap_or_default(), "--user-password", USER],
        context,
    )?;
    assert_eq!(outcome.outputs, vec![out_dir.join("plain-encrypt.pdf")]);
    assert!(out_dir.join("plain-encrypt.pdf").exists());
    Ok(())
}

#[test]
fn malformed_and_missing_inputs_map_to_their_categories() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let malformed = dir.path().join("malformed.pdf");
    std::fs::write(&malformed, b"not a pdf at all")?;
    let err = expect_err(run(
        "encrypt",
        &[
            malformed.to_str().unwrap_or_default(),
            "--user-password",
            USER,
        ],
        None,
    ));
    assert_eq!(err.exit_code(), 5);
    let err = expect_err(run(
        "encrypt",
        &["definitely-missing.pdf", "--user-password", USER],
        None,
    ));
    assert_eq!(err.exit_code(), 3);
    Ok(())
}

#[test]
fn encrypt_requires_a_password_or_a_restriction() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let err = expect_err(run("encrypt", &[input.to_str().unwrap_or_default()], None));
    assert_eq!(err.exit_code(), 2);
    // A restriction alone is a valid encryption (empty passwords).
    let outcome = run(
        "encrypt",
        &[input.to_str().unwrap_or_default(), "--deny-copy"],
        None,
    )?;
    assert!(outcome.outputs.first().is_some_and(|path| path.exists()));
    Ok(())
}

#[test]
fn conflicting_permission_flags_are_usage_errors() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let err = expect_err(run(
        "encrypt",
        &[
            input.to_str().unwrap_or_default(),
            "--allow-copy",
            "--deny-copy",
        ],
        None,
    ));
    assert_eq!(err.exit_code(), 2);
    assert!(!err.to_string().contains("sentinel"));
    Ok(())
}

#[test]
fn empty_user_password_opens_without_a_password() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let outcome = run(
        "encrypt",
        &[
            input.to_str().unwrap_or_default(),
            "--owner-password",
            OWNER,
            "--deny-modify",
        ],
        None,
    )?;
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    let engine = PdfEngine::new();
    let reopened = engine.open(&output, None)?;
    assert_eq!(
        reopened.encryption_permissions(),
        Some(PermissionSet::all().with(Permission::Modify, false))
    );
    assert!(engine.open(&output, Some(OWNER)).is_ok());
    Ok(())
}

/// Observer that cancels at the first opportunity.
struct CancellingObserver;

impl SecurityProgressObserver for CancellingObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
    fn is_cancelled(&self) -> bool {
        true
    }
}

#[test]
fn cancellation_writes_nothing() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let request = mpdfu_security::SecurityRequest::Encrypt {
        input: input.clone(),
        output: None,
        user_password: Some(Secret::from_text(USER)),
        owner_password: None,
        permissions: mpdfu_security::PermissionEdits::new(),
    };
    let err = expect_err(mpdfu_security::execute_request(
        &request,
        &context(None),
        &mut CancellingObserver,
    ));
    assert_eq!(err.exit_code(), 8);
    let entries: Vec<String> = std::fs::read_dir(dir.path())?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["plain.pdf"]);
    Ok(())
}

#[test]
fn request_debug_redacts_passwords() {
    let request = mpdfu_security::SecurityRequest::Encrypt {
        input: PathBuf::from("in.pdf"),
        output: None,
        user_password: Some(Secret::from_text(USER)),
        owner_password: Some(Secret::from_text(OWNER)),
        permissions: mpdfu_security::PermissionEdits::new(),
    };
    let rendered = format!("{request:?}");
    assert!(!rendered.contains(USER));
    assert!(!rendered.contains(OWNER));
    assert!(rendered.contains("redacted"));
}

#[cfg(unix)]
#[test]
fn outputs_are_written_with_restrictive_permissions() -> TestResult<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir()?;
    let input = write_plain(dir.path())?;
    let outcome = run(
        "encrypt",
        &[input.to_str().unwrap_or_default(), "--user-password", USER],
        None,
    )?;
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    let mode = std::fs::metadata(&output)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "sensitive outputs must be user-only");
    Ok(())
}
