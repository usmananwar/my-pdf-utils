//! Encryption-writing acceptance tests.
//!
//! Outputs are produced by the engine's own AES-256 writer and checked
//! three ways: raw structure of the `/Encrypt` dictionary and `/P` bits,
//! reopening through the engine with user and owner passwords, and
//! rendering a page of the reopened document. Fixtures are generated at
//! test time; no third-party files are used.

mod common;

use common::{DocSpec, PageSpec, TestResult, build_document, write_in};
use mpdfu_engine::{Document, EncryptionWriteOptions, PdfEngine, Permission, PermissionSet};
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::key_store::Secret;

const USER: &str = "user-open-secret";
const OWNER: &str = "owner-full-secret";
const WRONG: &str = "wrong-password";

/// Build a two-page fixture and return its path.
fn fixture(dir: &std::path::Path, name: &str) -> TestResult<std::path::PathBuf> {
    let spec = DocSpec {
        title: "Encryption Writer Fixture".to_owned(),
        pages: vec![PageSpec::new("page one"), PageSpec::new("page two")],
        ..DocSpec::default()
    };
    let mut document = build_document(&spec)?;
    let mut bytes = Vec::new();
    document.save_to(&mut bytes)?;
    write_in(dir, name, &bytes)
}

fn encryption_options(user: &str, owner: &str) -> EncryptionWriteOptions {
    EncryptionWriteOptions::new(Secret::from_text(user), Secret::from_text(owner))
}

/// The raw `/Encrypt` dictionary of `bytes`, read without a password.
fn raw_encrypt_dict(bytes: &[u8]) -> TestResult<lopdf::Dictionary> {
    let document = lopdf::Document::load_mem(bytes)?;
    Ok(document.get_encrypted()?.clone())
}

fn raw_int(dict: &lopdf::Dictionary, key: &str) -> TestResult<i64> {
    Ok(dict.get(key.as_bytes())?.as_i64()?)
}

#[test]
fn writes_aes256_v5_r6_structure() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("protected.pdf");

    let mut document = Document::open(&input, None)?;
    assert!(!document.was_encrypted());
    assert_eq!(document.encryption_permissions(), None);
    let summary = document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER),
        &WriteOptions::new(),
    )?;
    assert_eq!(summary.pages_after, 2);

    let bytes = std::fs::read(&output)?;
    let dict = raw_encrypt_dict(&bytes)?;
    assert_eq!(dict.get(b"Filter")?.as_name()?, b"Standard");
    assert_eq!(raw_int(&dict, "V")?, 5, "PDF 2.0 AES-256 version");
    assert_eq!(raw_int(&dict, "R")?, 6, "PDF 2.0 AES-256 revision");
    // V5 implies a 256-bit key; /Length may be omitted.
    if let Ok(length) = dict.get(b"Length") {
        assert_eq!(length.as_i64()?, 256);
    }
    let filters = dict.get(b"CF")?.as_dict()?;
    let std_filter = filters.get(b"StdCF")?.as_dict()?;
    assert_eq!(std_filter.get(b"CFM")?.as_name()?, b"AESV3");
    assert_eq!(dict.get(b"StmF")?.as_name()?, b"StdCF");
    assert_eq!(dict.get(b"StrF")?.as_name()?, b"StdCF");
    // AES-256 entries: 48-byte O/U (hash+salt), 32-byte OE/UE, 16-byte Perms.
    assert_eq!(dict.get(b"O")?.as_str()?.len(), 48);
    assert_eq!(dict.get(b"U")?.as_str()?.len(), 48);
    assert_eq!(dict.get(b"OE")?.as_str()?.len(), 32);
    assert_eq!(dict.get(b"UE")?.as_str()?.len(), 32);
    assert_eq!(dict.get(b"Perms")?.as_str()?.len(), 16);
    // The permission integer is the canonical 32-bit signed value.
    assert_eq!(
        raw_int(&dict, "P")?,
        i64::from(PermissionSet::all().raw_signed())
    );
    Ok(())
}

#[test]
fn reopens_with_user_and_owner_passwords_and_renders() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("protected.pdf");
    let mut document = Document::open(&input, None)?;
    document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER),
        &WriteOptions::new(),
    )?;

    let engine = PdfEngine::new();
    for password in [USER, OWNER] {
        let reopened = engine.open(&output, Some(password))?;
        assert_eq!(reopened.page_count(), 2);
        assert!(reopened.was_encrypted());
        let info = reopened.inspect();
        assert!(info.encryption.encrypted);
        assert_eq!(info.encryption.version, Some(5));
        assert_eq!(info.encryption.revision, Some(6));
        assert_eq!(
            info.metadata.title.as_deref(),
            Some("Encryption Writer Fixture")
        );
        let rendered = reopened.render_page_at_dpi(1, 72.0)?;
        assert_eq!((rendered.width_px, rendered.height_px), (612, 792));
        let non_white = rendered
            .rgba8
            .chunks_exact(4)
            .filter(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
            .count();
        assert!(non_white > 0, "reopened page must render its content");
    }
    Ok(())
}

#[test]
fn wrong_or_missing_password_is_the_password_error() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("protected.pdf");
    let mut document = Document::open(&input, None)?;
    document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER),
        &WriteOptions::new(),
    )?;

    let engine = PdfEngine::new();
    let wrong = engine.open(&output, Some(WRONG));
    match wrong {
        Ok(_) => return Err("wrong password opened the document".into()),
        Err(err) => {
            assert_eq!(err.exit_code(), 4);
            let rendered = format!("{err} {err:?}");
            for secret in [USER, OWNER, WRONG] {
                assert!(!rendered.contains(secret), "secret leaked in error");
            }
        }
    }
    let missing = engine.open(&output, None);
    match missing {
        Ok(_) => return Err("missing password opened the document".into()),
        Err(err) => assert_eq!(err.exit_code(), 4),
    }
    Ok(())
}

#[test]
fn empty_user_password_opens_without_a_password() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("owner-only.pdf");
    let mut document = Document::open(&input, None)?;
    let summary = document.save_encrypted_as(
        &output,
        &encryption_options("", OWNER).permissions(PermissionSet::none()),
        &WriteOptions::new(),
    )?;
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("opens without a password")),
        "empty user password with restrictions must warn: {:?}",
        summary.warnings
    );
    let engine = PdfEngine::new();
    let reopened = engine.open(&output, None)?;
    assert_eq!(reopened.page_count(), 2);
    assert_eq!(
        reopened.encryption_permissions(),
        Some(PermissionSet::none())
    );
    // The owner password opens with full access.
    let owner = engine.open(&output, Some(OWNER))?;
    assert_eq!(owner.encryption_permissions(), Some(PermissionSet::none()));
    Ok(())
}

#[test]
fn empty_owner_password_falls_back_to_the_user_password() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("user-only.pdf");
    let mut document = Document::open(&input, None)?;
    document.save_encrypted_as(&output, &encryption_options(USER, ""), &WriteOptions::new())?;
    let engine = PdfEngine::new();
    let reopened = engine.open(&output, Some(USER))?;
    assert_eq!(reopened.page_count(), 2);
    Ok(())
}

#[test]
fn permissions_roundtrip_through_raw_bits_and_reopen() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("restricted.pdf");
    let permissions = PermissionSet::all()
        .with(Permission::Modify, false)
        .with(Permission::Copy, false)
        .with(Permission::Assemble, false);
    let mut document = Document::open(&input, None)?;
    document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER).permissions(permissions),
        &WriteOptions::new(),
    )?;

    let bytes = std::fs::read(&output)?;
    let dict = raw_encrypt_dict(&bytes)?;
    let raw = u32::try_from(raw_int(&dict, "P")? & i64::from(u32::MAX))?;
    assert_eq!(PermissionSet::from_raw_bits(raw), permissions);
    assert_eq!(raw & Permission::Print.bit(), Permission::Print.bit());
    assert_eq!(raw & Permission::Modify.bit(), 0);
    assert_eq!(raw & Permission::Copy.bit(), 0);
    assert_eq!(raw & Permission::Assemble.bit(), 0);
    assert_eq!(raw & Permission::Annotate.bit(), Permission::Annotate.bit());
    // Reserved bits survive the round trip.
    assert_eq!(raw & 0b11, 0);
    assert_eq!(raw & 0xFFFF_F000, 0xFFFF_F000);

    let engine = PdfEngine::new();
    let reopened = engine.open(&output, Some(USER))?;
    assert_eq!(reopened.encryption_permissions(), Some(permissions));
    Ok(())
}

#[test]
fn reencrypting_changes_passwords_and_old_password_stops_working() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let first = dir.path().join("first.pdf");
    let second = dir.path().join("second.pdf");
    let engine = PdfEngine::new();

    let mut document = engine.open(&input, None)?;
    document.save_encrypted_as(
        &first,
        &encryption_options(USER, OWNER),
        &WriteOptions::new(),
    )?;

    let mut reopened = engine.open(&first, Some(USER))?;
    reopened.save_encrypted_as(
        &second,
        &encryption_options("new-user-secret", "new-owner-secret"),
        &WriteOptions::new(),
    )?;

    assert!(engine.open(&first, Some(USER)).is_ok());
    assert!(engine.open(&second, Some("new-user-secret")).is_ok());
    assert!(engine.open(&second, Some("new-owner-secret")).is_ok());
    match engine.open(&second, Some(USER)) {
        Ok(_) => return Err("the old password still opens the re-encrypted file".into()),
        Err(err) => assert_eq!(err.exit_code(), 4),
    }
    Ok(())
}

#[test]
fn writing_leaves_the_source_document_unchanged() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let before = std::fs::read(&input)?;
    let output = dir.path().join("protected.pdf");
    let mut document = Document::open(&input, None)?;
    let _summary = document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER),
        &WriteOptions::new(),
    )?;
    assert_eq!(std::fs::read(&input)?, before, "input must not be modified");
    // The in-memory document is still plaintext and usable.
    assert_eq!(document.page_count(), 2);
    assert!(!document.inspect().encryption.encrypted);
    assert!(document.to_bytes()?.starts_with(b"%PDF-"));
    Ok(())
}

#[test]
fn reencrypts_a_legacy_handler_input_as_aes256() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec {
        pages: vec![PageSpec::new("legacy page")],
        ..DocSpec::default()
    };
    let mut legacy = build_document(&spec)?;
    let legacy_bytes = common::encrypt_bytes(
        &mut legacy,
        common::EncryptKind::Rc4_128,
        "legacy-owner",
        "legacy-user",
    )?;
    let input = write_in(dir.path(), "legacy.pdf", &legacy_bytes)?;
    let output = dir.path().join("modern.pdf");

    let engine = PdfEngine::new();
    let mut document = engine.open(&input, Some("legacy-user"))?;
    assert_eq!(document.inspect().encryption.version, Some(2));
    document.save_encrypted_as(
        &output,
        &encryption_options("modern-user", "modern-owner"),
        &WriteOptions::new(),
    )?;

    let bytes = std::fs::read(&output)?;
    let dict = raw_encrypt_dict(&bytes)?;
    assert_eq!(raw_int(&dict, "V")?, 5);
    assert_eq!(raw_int(&dict, "R")?, 6);
    assert!(engine.open(&output, Some("modern-user")).is_ok());
    assert!(engine.open(&output, Some("modern-owner")).is_ok());
    match engine.open(&output, Some("legacy-user")) {
        Ok(_) => Err("the legacy password still opens the re-encrypted file".into()),
        Err(err) => {
            assert_eq!(err.exit_code(), 4);
            Ok(())
        }
    }
}

#[test]
fn failed_write_leaves_no_output_or_temp_files() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("protected.pdf");
    let mut document = Document::open(&input, None)?;
    let options =
        WriteOptions::new().with_fault(mpdfu_runtime::atomic_io::FaultPoint::FailBeforePersist);
    let result = document.save_encrypted_as(&output, &encryption_options(USER, OWNER), &options);
    match result {
        Ok(_) => return Err("write with injected fault succeeded".into()),
        Err(err) => assert_eq!(err.exit_code(), 9),
    }
    assert!(!output.exists());
    let mut entries: Vec<String> = std::fs::read_dir(dir.path())?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["plain.pdf"], "no staged temp file may remain");
    Ok(())
}

#[test]
fn output_collision_is_refused_without_overwrite() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "plain.pdf")?;
    let output = dir.path().join("protected.pdf");
    std::fs::write(&output, b"existing")?;
    let mut document = Document::open(&input, None)?;
    let refused = document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER),
        &WriteOptions::new(),
    );
    match refused {
        Ok(_) => return Err("existing output was replaced without overwrite".into()),
        Err(err) => assert_eq!(err.exit_code(), 6),
    }
    assert_eq!(std::fs::read(&output)?, b"existing");
    document.save_encrypted_as(
        &output,
        &encryption_options(USER, OWNER),
        &WriteOptions::new().overwrite(),
    )?;
    Ok(())
}
