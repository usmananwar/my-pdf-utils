//! Password-protected input acceptance tests.
//!
//! Fixtures are produced with the parser library's standard
//! security-handler writer for every handler we claim to read:
//! RC4-40 (V1/R2), RC4-128 (V2/R3), AES-128 (V4/R4), and AES-256
//! (V5/R6). Correct user and owner passwords open; wrong and missing
//! passwords produce the runtime password error (exit 4) with no
//! password material in the error text or in `Document` debug output.

mod common;

use common::{DocSpec, EncryptKind, PageSpec, TestResult, build_document, encrypt_bytes, write_in};
use mpdfu_engine::PdfEngine;
use mpdfu_runtime::MpdfuError;
use mpdfu_runtime::error::PasswordReason;

const OWNER: &str = "owner-secret-value";
const USER: &str = "user-secret-value";
const WRONG: &str = "not-the-password";

fn encrypted_bytes(kind: EncryptKind) -> TestResult<Vec<u8>> {
    let spec = DocSpec {
        title: "Protected Fixture".to_owned(),
        pages: vec![
            PageSpec::new("secret page one"),
            PageSpec::new("secret page two"),
        ],
        ..DocSpec::default()
    };
    let mut doc = build_document(&spec)?;
    encrypt_bytes(&mut doc, kind, OWNER, USER)
}

fn password_reason(err: &MpdfuError) -> Option<PasswordReason> {
    match err {
        MpdfuError::Password { reason, .. } => Some(*reason),
        _ => None,
    }
}

#[test]
fn every_supported_handler_opens_with_user_and_owner_passwords() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    for kind in [
        EncryptKind::Rc4Forty,
        EncryptKind::Rc4_128,
        EncryptKind::Aes128,
        EncryptKind::Aes256,
    ] {
        let bytes = encrypted_bytes(kind)?;
        let name = format!("encrypted-{kind:?}.pdf");
        let path = write_in(dir.path(), &name, &bytes)?;
        let (expected_version, expected_revision) = kind.version_revision();

        for password in [USER, OWNER] {
            let doc = engine.open(&path, Some(password))?;
            assert_eq!(doc.page_count(), 2, "{kind:?}");
            let info = doc.inspect();
            assert!(info.encryption.encrypted, "{kind:?}");
            assert_eq!(info.encryption.version, Some(expected_version), "{kind:?}");
            assert_eq!(
                info.encryption.revision,
                Some(expected_revision),
                "{kind:?}"
            );
            assert_eq!(
                info.metadata.title.as_deref(),
                Some("Protected Fixture"),
                "{kind:?}: decrypted metadata must be readable"
            );
        }

        // Wrong password: exit 4, Incorrect reason, no secrets in text.
        let wrong = engine.open(&path, Some(WRONG));
        match wrong {
            Ok(_) => return Err(format!("wrong password opened {kind:?}").into()),
            Err(err) => {
                assert_eq!(err.exit_code(), 4, "{kind:?}");
                assert_eq!(
                    password_reason(&err),
                    Some(PasswordReason::Incorrect),
                    "{kind:?}"
                );
                let rendered = format!("{err} {err:?}");
                for secret in [OWNER, USER, WRONG] {
                    assert!(
                        !rendered.contains(secret),
                        "{kind:?}: secret leaked in error"
                    );
                }
            }
        }

        // Missing password: exit 4, Required reason.
        let missing = engine.open(&path, None);
        match missing {
            Ok(_) => return Err(format!("missing password opened {kind:?}").into()),
            Err(err) => {
                assert_eq!(err.exit_code(), 4, "{kind:?}");
                assert_eq!(
                    password_reason(&err),
                    Some(PasswordReason::Required),
                    "{kind:?}"
                );
            }
        }

        // Path-only inspection follows the same rule.
        let inspected = engine.inspect_document(&path);
        match inspected {
            Ok(_) => return Err(format!("passwordless inspection opened {kind:?}").into()),
            Err(err) => assert_eq!(err.exit_code(), 4, "{kind:?}"),
        }
        let inspected_ok = engine.inspect_document_with_password(&path, Some(USER))?;
        assert_eq!(inspected_ok.page_count, 2, "{kind:?}");
    }
    Ok(())
}

#[test]
fn document_debug_never_contains_password_material() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    let path = write_in(
        dir.path(),
        "debug.pdf",
        &encrypted_bytes(EncryptKind::Aes256)?,
    )?;
    let doc = engine.open(&path, Some(USER))?;
    let rendered = format!("{doc:?}");
    assert!(!rendered.contains(USER));
    assert!(!rendered.contains(OWNER));
    assert!(rendered.contains("Document"));
    Ok(())
}

#[test]
fn empty_user_password_opens_without_a_password() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    let spec = DocSpec {
        pages: vec![PageSpec::new("open secret")],
        ..DocSpec::default()
    };
    let mut doc = build_document(&spec)?;
    let bytes = encrypt_bytes(&mut doc, EncryptKind::Rc4_128, OWNER, "")?;
    let path = write_in(dir.path(), "empty-user.pdf", &bytes)?;
    let opened = engine.open(&path, None)?;
    assert_eq!(opened.page_count(), 1);
    assert!(opened.inspect().encryption.encrypted);
    Ok(())
}

#[test]
fn encrypted_document_renders_and_saves_unencrypted_with_warning() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    let path = write_in(
        dir.path(),
        "render-me.pdf",
        &encrypted_bytes(EncryptKind::Aes128)?,
    )?;
    let mut doc = engine.open(&path, Some(USER))?;
    let rendered = doc.render_page_at_dpi(1, 72.0)?;
    assert_eq!((rendered.width_px, rendered.height_px), (612, 792));
    let non_white = rendered
        .rgba8
        .chunks_exact(4)
        .filter(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
        .count();
    assert!(non_white > 0, "decrypted page must render its content");

    let out = dir.path().join("saved-plain.pdf");
    let summary = doc.save_as(&out, &mpdfu_runtime::atomic_io::WriteOptions::new())?;
    assert!(
        summary.warnings.iter().any(|w| w.contains("not encrypted")),
        "save of a decrypted document must warn: {:?}",
        summary.warnings
    );
    let reopened = engine.open(&out, None)?;
    assert_eq!(reopened.page_count(), 2);
    assert!(!reopened.inspect().encryption.encrypted);
    Ok(())
}
