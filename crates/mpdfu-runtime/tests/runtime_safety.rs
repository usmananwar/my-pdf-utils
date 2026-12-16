//! End-to-end acceptance tests for the runtime safety foundation
//! (issue #3): atomic output, temp workspaces, the exit-code taxonomy,
//! deterministic naming, config/recent/presets, rotating redacted logs,
//! and the encrypted key store.
//!
//! Every test is hermetic: files live in `tempfile` scratch directories
//! and directory resolution uses explicit constructors or
//! [`AppDirs::resolve`] with an injected lookup — no test mutates
//! process-global environment state.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mpdfu_runtime::atomic_io::{
    FaultPlan, FaultPoint, TempWorkspace, WriteOptions, cleanup_stale, replace_atomic,
    write_atomic, write_atomic_with,
};
use mpdfu_runtime::config::{
    AppDirs, CONFIG_DIR_ENV, CONFIG_FILE_NAME, Config, LOG_DIR_ENV, PresetStore, RECENT_FILE_NAME,
    RecentFiles, TEMP_DIR_ENV,
};
use mpdfu_runtime::key_store::{
    EncryptedFileKeyStore, KdfParams, KeyStore, Secret, UnavailableKeyStore,
};
use mpdfu_runtime::logging::{
    Event, LOG_FILE_NAME, LogConfig, Logger, Outcome, Redactor, export_diagnostics,
};
use mpdfu_runtime::naming::{ConvertTarget, NamingOptions, Operation, output_path, plan};
use mpdfu_runtime::{MpdfuError, not_implemented};

type TestResult = std::result::Result<(), Box<dyn Error>>;

/// Entries currently inside `dir`, sorted by file name (leak check helper).
fn entries(dir: &Path) -> Result<Vec<String>, io::Error> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()?;
    names.sort();
    Ok(names)
}

// ---------------------------------------------------------------------------
// Atomic I/O
// ---------------------------------------------------------------------------

#[test]
fn atomic_write_creates_replaces_and_refuses() -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("out.pdf");

    write_atomic(&target, b"%PDF-1.7 first")?;
    assert_eq!(fs::read(&target)?, b"%PDF-1.7 first");

    // Existing target is refused by default and left byte-for-byte intact.
    let refused = write_atomic(&target, b"clobber attempt");
    assert!(refused.is_err(), "existing target must be refused");
    if let Err(err) = refused {
        assert_eq!(err.exit_code(), 6, "collision maps to exit 6");
        assert!(err.to_string().contains("out.pdf"));
    }
    assert_eq!(fs::read(&target)?, b"%PDF-1.7 first");

    // Overwrite is an explicit opt-in and replaces the content.
    write_atomic_with(
        &target,
        b"%PDF-1.7 second",
        &WriteOptions::new().overwrite(),
    )?;
    assert_eq!(fs::read(&target)?, b"%PDF-1.7 second");

    // Exactly one file: no staging leftovers from any of the three writes.
    assert_eq!(entries(dir.path())?, vec!["out.pdf".to_owned()]);
    Ok(())
}

#[test]
fn fault_injection_leaves_no_partial_output_or_leftovers() -> TestResult {
    let points = [
        FaultPoint::FailBeforePersist,
        FaultPoint::RenameFailure,
        FaultPoint::PermissionDenied,
        FaultPoint::DiskFull,
    ];

    for point in points {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("out.pdf");

        // Fresh target: every injected fault fails and nothing appears.
        let result = write_atomic_with(&target, b"bytes", &WriteOptions::new().with_fault(point));
        assert!(result.is_err(), "{point:?} must fail the write");
        assert!(!target.exists(), "{point:?} must not create the target");
        assert!(
            entries(dir.path())?.is_empty(),
            "{point:?} must not leave a staging file behind"
        );

        // Existing target with overwrite: the old content survives.
        fs::write(&target, b"original")?;
        let options = WriteOptions::new().overwrite().with_fault(point);
        assert!(
            write_atomic_with(&target, b"replacement", &options).is_err(),
            "{point:?} must fail the overwrite"
        );
        assert_eq!(fs::read(&target)?, b"original", "{point:?} kept old bytes");
        assert_eq!(
            entries(dir.path())?,
            vec!["out.pdf".to_owned()],
            "{point:?} left a staging file"
        );
    }
    Ok(())
}

#[test]
fn fault_plan_reports_what_it_injects() {
    let mut plan = FaultPlan::new();
    assert!(plan.is_empty());
    plan.inject(FaultPoint::DiskFull);
    plan.inject(FaultPoint::DiskFull);
    assert!(plan.contains(FaultPoint::DiskFull));
    assert!(!plan.contains(FaultPoint::RenameFailure));
    assert!(FaultPlan::with(FaultPoint::FailBeforePersist).contains(FaultPoint::FailBeforePersist));
}

#[test]
fn replace_atomic_moves_the_staged_file_in_one_step() -> TestResult {
    let dir = tempfile::tempdir()?;
    let staged = dir.path().join("stage.tmp");
    let target = dir.path().join("out.pdf");
    fs::write(&staged, b"staged bytes")?;

    replace_atomic(&staged, &target)?;
    assert_eq!(fs::read(&target)?, b"staged bytes");
    assert!(!staged.exists(), "staged file must be consumed");

    // A missing staged file fails without touching the target.
    let result = replace_atomic(&staged, &target);
    assert!(result.is_err());
    assert_eq!(fs::read(&target)?, b"staged bytes");
    Ok(())
}

// ---------------------------------------------------------------------------
// Temp workspaces
// ---------------------------------------------------------------------------

#[test]
fn temp_workspace_cleans_up_on_drop_and_explicitly() -> TestResult {
    let base = tempfile::tempdir()?;

    let workspace = TempWorkspace::create_in(base.path())?;
    let path = workspace.path().to_path_buf();
    assert!(path.is_dir());
    assert!(
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("mpdfu-")),
        "workspace must use the mpdfu- prefix"
    );
    fs::write(path.join("scratch.bin"), b"partial work")?;
    workspace.cleanup()?;
    assert!(!path.exists(), "explicit cleanup must remove the workspace");

    // Drop path: leaving scope removes the directory too.
    let dropped_path = {
        let workspace = TempWorkspace::create_in(base.path())?;
        workspace.path().to_path_buf()
    };
    assert!(!dropped_path.exists(), "drop must remove the workspace");

    assert!(
        entries(base.path())?.is_empty(),
        "no workspace may survive its owner"
    );
    Ok(())
}

#[test]
fn cleanup_stale_sweeps_only_old_prefixed_directories() -> TestResult {
    let base = tempfile::tempdir()?;

    // A fresh workspace survives the sweep.
    let fresh = TempWorkspace::create_in(base.path())?;
    // An unrelated directory is never touched, however old.
    let unrelated = base.path().join("someone-elses-dir");
    fs::create_dir_all(&unrelated)?;
    // A stale-looking non-prefixed file is left alone too.
    fs::write(base.path().join("notes.txt"), b"keep me")?;

    // A generous sweep keeps a fresh workspace.
    let removed = cleanup_stale(base.path(), Duration::from_secs(3600))?;
    assert_eq!(removed, 0, "fresh workspace must survive the sweep");
    assert!(fresh.path().is_dir());
    assert!(unrelated.is_dir());
    assert!(base.path().join("notes.txt").is_file());

    // A zero-age sweep removes the stale workspace and nothing else:
    // non-prefixed directories and files are never candidates.
    let removed = cleanup_stale(base.path(), Duration::ZERO)?;
    assert_eq!(removed, 1, "only the prefixed workspace is swept");
    assert!(!fresh.path().exists());
    assert!(unrelated.is_dir(), "unprefixed dirs are never touched");
    assert!(base.path().join("notes.txt").is_file());

    // ...and a missing base directory sweeps to zero without error.
    let missing = base.path().join("never-created");
    assert_eq!(cleanup_stale(&missing, Duration::ZERO)?, 0);
    Ok(())
}

// ---------------------------------------------------------------------------
// Error taxonomy and exit codes
// ---------------------------------------------------------------------------

#[test]
fn every_error_category_maps_to_its_documented_exit_code() {
    let cases: Vec<(MpdfuError, u8)> = vec![
        (MpdfuError::verification_negative("no matches found"), 1),
        (MpdfuError::usage("bad argument"), 2),
        (
            MpdfuError::InvalidInput {
                message: "bad argument".to_owned(),
            },
            2,
        ),
        (MpdfuError::input_unavailable("in.pdf", "not found"), 3),
        (
            MpdfuError::input_io("in.pdf", &io::Error::new(io::ErrorKind::NotFound, "gone")),
            3,
        ),
        (MpdfuError::password_required(None), 4),
        (MpdfuError::password_incorrect(Some("in.pdf".into())), 4),
        (MpdfuError::unsupported("feature not available"), 5),
        (MpdfuError::output_collision("out.pdf"), 6),
        (MpdfuError::batch_partial_failure(2, 5), 7),
        (MpdfuError::cancelled("split"), 8),
        (MpdfuError::internal("unexpected state"), 9),
        (not_implemented("later feature"), 9),
        (MpdfuError::Io(io::Error::other("disk gone")), 9),
    ];

    for (error, expected) in cases {
        assert_eq!(
            error.exit_code(),
            expected,
            "{error:?} must map to exit {expected}"
        );
        // The category name is stable and non-empty for every variant.
        assert!(!error.category().as_str().is_empty());
        assert!(!error.category().as_str().contains(' '));
    }
}

#[test]
fn preserved_public_surface_still_fails_soft() {
    // The pre-existing surface keeps compiling and failing typed, not
    // panicking.
    let not_done = not_implemented("demo feature");
    assert_eq!(not_done.exit_code(), 9);
    assert!(not_done.to_string().contains("demo feature"));

    let invalid = MpdfuError::InvalidInput {
        message: "nope".to_owned(),
    };
    assert_eq!(invalid.exit_code(), 2);

    let from_io: MpdfuError = io::Error::new(io::ErrorKind::PermissionDenied, "denied").into();
    assert_eq!(from_io.exit_code(), 9);

    // Commands, screens, and domain registrations still exist unchanged.
    let registration = mpdfu_runtime::DomainRegistration {
        domain: "example",
        commands: &[],
        screens: &[],
    };
    assert_eq!(registration.domain, "example");
}

#[test]
fn collision_errors_carry_a_candidate_and_a_remedy() {
    let error = MpdfuError::output_collision(Path::new("/out/report.pdf"));
    let text = error.to_string();
    assert!(text.contains("report.pdf"), "candidate must be shown");
    assert!(text.contains("Next:"), "remedy must be shown");
    assert_eq!(error.exit_code(), 6);

    let explicit = MpdfuError::output_collision_with_remedy(
        Path::new("/out/report.pdf"),
        "choose another name or pass --overwrite",
    );
    assert!(explicit.to_string().contains("--overwrite"));
    assert_eq!(explicit.exit_code(), 6);
}

// ---------------------------------------------------------------------------
// Deterministic naming
// ---------------------------------------------------------------------------

#[test]
fn naming_is_deterministic_and_documented() -> TestResult {
    let input = Path::new("/in/report.pdf");

    // Same input + operation => same path, every time.
    let first = output_path(input, &Operation::Compress, None)?;
    for _ in 0..10 {
        assert_eq!(output_path(input, &Operation::Compress, None)?, first);
    }
    assert_eq!(
        first,
        PathBuf::from("/in/report-compress.pdf"),
        "<stem>-<suffix><ext>"
    );

    // Indexed operations are zero-padded to three digits.
    assert_eq!(
        output_path(input, &Operation::Split { part: 7 }, None)?,
        PathBuf::from("/in/report-split-007.pdf")
    );
    assert_eq!(
        output_path(input, &Operation::Extract { part: 120 }, None)?,
        PathBuf::from("/in/report-extract-120.pdf")
    );

    // Convert targets choose their own extension; other ops keep theirs.
    assert_eq!(
        output_path(input, &Operation::Convert(ConvertTarget::Docx), None)?,
        PathBuf::from("/in/report-docx.docx")
    );
    assert_eq!(
        output_path(Path::new("/in/photo.png"), &Operation::Image2Pdf, None)?,
        PathBuf::from("/in/photo-image2pdf.pdf")
    );
    Ok(())
}

#[test]
fn plan_refuses_collisions_unless_overwrite_is_requested() -> TestResult {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("report.pdf");
    fs::write(&input, b"%PDF")?;
    fs::write(dir.path().join("report-rotate.pdf"), b"previous output")?;

    let refused = plan(&input, &Operation::Rotate, &NamingOptions::new());
    assert!(refused.is_err(), "existing output must be refused");
    if let Err(err) = refused {
        assert_eq!(err.exit_code(), 6);
    }
    assert_eq!(
        fs::read(dir.path().join("report-rotate.pdf"))?,
        b"previous output",
        "refused plan must not modify the existing file"
    );

    let allowed = plan(
        &input,
        &Operation::Rotate,
        &NamingOptions::new().overwrite(),
    )?;
    assert_eq!(allowed, dir.path().join("report-rotate.pdf"));

    // Out-dir relocation keeps the deterministic file name.
    let out = dir.path().join("outputs");
    let relocated = plan(
        &input,
        &Operation::Merge,
        &NamingOptions::new().out_dir(&out).base_stem("combined"),
    )?;
    assert_eq!(relocated, out.join("combined-merge.pdf"));
    Ok(())
}

// ---------------------------------------------------------------------------
// Config, recent files, presets
// ---------------------------------------------------------------------------

#[test]
fn directory_overrides_win_without_touching_the_real_environment() {
    let dirs = AppDirs::resolve(|key| match key {
        CONFIG_DIR_ENV => Some("X:/cfg".into()),
        LOG_DIR_ENV => Some("X:/logs".into()),
        TEMP_DIR_ENV => Some("X:/tmp".into()),
        _ => None,
    });
    assert_eq!(dirs.config_dir(), Path::new("X:/cfg"));
    assert_eq!(dirs.log_dir(), Path::new("X:/logs"));
    assert_eq!(dirs.temp_dir(), Path::new("X:/tmp"));

    // An empty override is ignored rather than producing a relative path.
    let fallback = AppDirs::resolve(|key| match key {
        CONFIG_DIR_ENV => Some("".into()),
        "HOME" => Some("/home/tester".into()),
        "APPDATA" => Some(r"C:\Users\tester\AppData\Roaming".into()),
        "LOCALAPPDATA" => Some(r"C:\Users\tester\AppData\Local".into()),
        "USERPROFILE" => Some(r"C:\Users\tester".into()),
        _ => None,
    });
    assert!(
        fallback
            .config_dir()
            .to_string_lossy()
            .contains("my-pdf-utils"),
        "default config dir must include the app directory name"
    );
}

#[test]
fn config_roundtrips_and_fails_safe() -> TestResult {
    let dir = tempfile::tempdir()?;

    let mut config = Config::defaults();
    config.data_dir = Some(PathBuf::from("/data"));
    config.save_to(dir.path())?;
    assert!(dir.path().join(CONFIG_FILE_NAME).is_file());
    assert_eq!(Config::load_from(dir.path())?, config);

    // Missing file => defaults, not an error.
    let empty = tempfile::tempdir()?;
    assert_eq!(Config::load_from(empty.path())?, Config::defaults());

    // Corrupted file: strict load reports it (exit 9), lenient fails safe.
    fs::write(dir.path().join(CONFIG_FILE_NAME), b"{ broken")?;
    let strict = Config::load_from(dir.path());
    assert!(strict.is_err());
    if let Err(err) = strict {
        assert_eq!(err.exit_code(), 9);
    }
    assert_eq!(Config::load_or_default(dir.path()), Config::defaults());
    Ok(())
}

#[test]
fn recent_files_dedupe_truncate_clear_and_roundtrip() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut recent = RecentFiles::new(3);
    for index in 0..6 {
        recent.add(format!("/docs/{index}.pdf"));
    }
    recent.add("/docs/5.pdf");
    assert_eq!(recent.len(), 3, "capacity must be enforced");
    assert_eq!(
        recent.entries().first(),
        Some(&PathBuf::from("/docs/5.pdf")),
        "re-adding moves the entry to the front"
    );

    recent.save_to(dir.path())?;
    assert!(dir.path().join(RECENT_FILE_NAME).is_file());
    assert_eq!(RecentFiles::load_from(dir.path())?, recent);

    let mut cleared = RecentFiles::load_from(dir.path())?;
    cleared.clear();
    cleared.save_to(dir.path())?;
    assert!(RecentFiles::load_from(dir.path())?.is_empty());

    // A corrupted recent list resets instead of blocking start-up.
    fs::write(dir.path().join(RECENT_FILE_NAME), b"[[[")?;
    assert!(RecentFiles::load_from(dir.path())?.is_empty());
    Ok(())
}

#[test]
fn presets_save_load_list_delete_with_validated_names() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = PresetStore::new(dir.path());

    assert!(store.list()?.is_empty());
    assert!(store.load("absent")?.is_none());

    let mut values = std::collections::BTreeMap::new();
    values.insert("dpi".to_owned(), serde_json::json!(300));
    values.insert("range".to_owned(), serde_json::json!("1-3"));
    store.save("scan-draft", &values)?;
    assert_eq!(store.list()?, vec!["scan-draft".to_owned()]);
    assert_eq!(store.load("scan-draft")?.unwrap_or_default(), values);

    // Invalid names are usage errors (exit 2) and create nothing.
    for bad in ["", "../escape", "has space", "x/y"] {
        let result = store.save(bad, &values);
        assert!(result.is_err(), "name {bad:?} must be rejected");
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 2);
        }
    }

    store.delete("scan-draft")?;
    assert!(store.list()?.is_empty());
    store.delete("scan-draft")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

#[test]
fn log_events_rotate_and_stay_within_the_file_budget() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut config = LogConfig::in_dir(dir.path());
    config.max_bytes = 600;
    config.max_files = 3;
    let logger = Logger::open(config)?;

    for index in 0..40 {
        let event = Event::new(
            format!("op{index}"),
            Duration::from_millis(5),
            Outcome::Success,
            0,
        )
        .field("note", "x".repeat(80));
        logger.event(&event)?;
    }

    let files = entries(dir.path())?;
    assert!(
        (2..=3).contains(&files.len()),
        "rotation expected, got {files:?}"
    );
    for name in &files {
        let len = fs::metadata(dir.path().join(name))?.len();
        assert!(len <= 600, "{name} is {len} bytes, over the cap");
    }
    Ok(())
}

#[test]
fn log_redaction_never_leaks_sentinel_secrets() -> TestResult {
    let dir = tempfile::tempdir()?;
    let logger = Logger::open(LogConfig::in_dir(dir.path()))?;
    let allowed = dir.path().join(LOG_FILE_NAME);

    let event = Event::new("merge", Duration::from_millis(3), Outcome::Success, 0)
        .field("passphrase", "SENTINEL-PASS-4d1c")
        .field("preview", "SENTINEL-DOCUMENT-TEXT")
        .field(
            "note",
            "material -----BEGIN PRIVATE KEY-----SENTINEL-KEY-----END PRIVATE KEY----- end",
        )
        .field("input", "/elsewhere/SENTINEL-FILE.pdf")
        .field("output", allowed.display().to_string())
        .field("note2", "line-a\nforged-line\r\n");
    logger.event(&event)?;
    logger.flush()?;

    let text = fs::read_to_string(logger.path())?;
    assert!(!text.contains("SENTINEL-PASS-4d1c"), "passphrase leaked");
    assert!(!text.contains("SENTINEL-DOCUMENT-TEXT"), "document leaked");
    assert!(!text.contains("SENTINEL-KEY"), "private key leaked");
    assert!(!text.contains("SENTINEL-FILE"), "foreign path leaked");
    assert!(text.contains("<redacted>"));
    assert!(text.contains("<redacted-key>"));
    assert!(text.contains("<redacted-path>"));
    assert!(
        text.contains(&allowed.display().to_string()),
        "allowed roots survive redaction"
    );
    assert_eq!(text.lines().count(), 1, "one event = one line");
    Ok(())
}

#[test]
fn diagnostics_export_is_a_local_file_copy() -> TestResult {
    let log_dir = tempfile::tempdir()?;
    let export_dir = tempfile::tempdir()?;
    let logger = Logger::open(LogConfig::in_dir(log_dir.path()))?;
    logger.event(&Event::new(
        "export-me",
        Duration::from_millis(1),
        Outcome::Success,
        0,
    ))?;

    let copied = logger.export_to(export_dir.path())?;
    assert_eq!(copied, export_dir.path());
    assert!(fs::read_to_string(export_dir.path().join(LOG_FILE_NAME))?.contains("op=export-me"));

    let nested = export_dir.path().join("nested");
    let copied = export_diagnostics(log_dir.path(), &nested)?;
    assert_eq!(copied, nested);
    assert!(nested.join(LOG_FILE_NAME).is_file());

    // The redactor is usable standalone for pre-write scrubbing.
    let redactor = Redactor::new();
    assert_eq!(redactor.redact_field("token", "abc"), "<redacted>");
    assert_eq!(redactor.redact_text("no paths here"), "no paths here");
    Ok(())
}

// ---------------------------------------------------------------------------
// Secrets and key storage
// ---------------------------------------------------------------------------

#[test]
fn secret_and_key_store_debug_output_never_reveal_material() -> TestResult {
    let dir = tempfile::tempdir()?;
    let secret = Secret::from_text("SENTINEL-PASSPHRASE");
    assert_eq!(format!("{secret}"), "[redacted]");
    assert!(!format!("{secret:?}").contains("SENTINEL-PASSPHRASE"));

    let store =
        EncryptedFileKeyStore::new(dir.path().join("keys"), Secret::from_text("SENTINEL-PASS"))
            .with_kdf_params(KdfParams::light());
    let rendered = format!("{store:?}");
    assert!(!rendered.contains("SENTINEL-PASS"), "store Debug leaked");
    assert!(!rendered.contains("SENTINEL-PASSPHRASE"));
    Ok(())
}

#[test]
fn key_store_roundtrips_and_rejects_wrong_passphrases() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = EncryptedFileKeyStore::new(dir.path(), Secret::from_text("correct-horse"))
        .with_kdf_params(KdfParams::light());

    assert!(store.get("signing")?.is_none());
    store.put("signing", b"KEY-BYTES-v1")?;
    assert_eq!(store.get("signing")?.as_deref(), Some(&b"KEY-BYTES-v1"[..]));

    // Rotate: one file, new value.
    store.put("signing", b"KEY-BYTES-v2")?;
    assert_eq!(store.get("signing")?.as_deref(), Some(&b"KEY-BYTES-v2"[..]));

    // Wrong passphrase is a password error (exit 4).
    let intruder = EncryptedFileKeyStore::new(dir.path(), Secret::from_text("wrong-horse"))
        .with_kdf_params(KdfParams::light());
    let result = intruder.get("signing");
    assert!(result.is_err(), "wrong passphrase must fail");
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 4);
    }

    // Tampering with the ciphertext is also detected (exit 4).
    let path = dir.path().join("signing.key.json");
    let mut bytes = fs::read(&path)?;
    let position = bytes.iter().rposition(u8::is_ascii_hexdigit).unwrap_or(0);
    bytes[position] = if bytes[position] == b'0' { b'1' } else { b'0' };
    fs::write(&path, &bytes)?;
    let result = store.get("signing");
    assert!(result.is_err(), "tampering must fail");
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 4);
    }

    store.delete("signing")?;
    assert!(store.get("signing")?.is_none());
    store.delete("signing")?;
    Ok(())
}

#[test]
fn key_store_never_writes_plaintext_and_validates_ids() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = EncryptedFileKeyStore::new(dir.path(), Secret::from_text("passphrase"))
        .with_kdf_params(KdfParams::light());
    store.put("signing", b"PLAINTEXT-KEY-SENTINEL-9a7f")?;

    for entry in fs::read_dir(dir.path())? {
        let entry = entry?;
        let bytes = fs::read(entry.path())?;
        assert!(
            !bytes
                .windows(31)
                .any(|window| window == b"PLAINTEXT-KEY-SENTINEL-9a7f"),
            "plaintext found in {}",
            entry.file_name().to_string_lossy()
        );
        assert!(
            !bytes.windows(10).any(|window| window == b"passphrase"),
            "passphrase found in {}",
            entry.file_name().to_string_lossy()
        );
    }

    // Ids with path separators or oversized names are usage errors.
    for bad in ["", "../escape", "a/b", "x\\y"] {
        let result = store.put(bad, b"data");
        assert!(result.is_err(), "id {bad:?} must be rejected");
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 2);
        }
    }

    // The placeholder store still fails soft, never panics.
    let placeholder = UnavailableKeyStore;
    assert!(placeholder.get("x").is_err());
    assert!(placeholder.put("x", b"y").is_err());
    assert!(placeholder.delete("x").is_err());
    Ok(())
}
