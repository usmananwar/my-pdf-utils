//! Contract tests for the implemented `ocr` and `langpack` verbs.
//!
//! Help, JSON envelopes, schemas, exit codes, dry-run, collisions, and a
//! 20-item batch run are exercised without network access. Fixture packs and
//! documents are generated in temporary directories.

#![allow(
    dead_code,
    reason = "the shared support module exposes helpers used by other CLI test binaries"
)]

mod support;

use std::io::Cursor;
use std::path::{Path, PathBuf};

use mpdfu_cli::{run_io, verb_help_text};
use serde_json::Value;
use support::{
    DocSpec, PageSpec, TestResult, build_bytes, load_json, validate_against_schema, write_in,
};

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn run(args: &[String]) -> (u8, String, String) {
    let env_lookup = |key: &str| {
        if matches!(
            key,
            "MPDFU_TESSERACT" | "TESSDATA_PREFIX" | "MPDFU_PASSWORD"
        ) {
            std::env::var(key).ok()
        } else {
            None
        }
    };
    let mut stdin = Cursor::new(Vec::<u8>::new());
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_io(
        args,
        &env_lookup,
        &mut stdin,
        false,
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn schema(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schemas")
        .join(name)
}

fn envelope(stdout: &str) -> TestResult<Value> {
    Ok(serde_json::from_str(stdout)?)
}

fn document(dir: &Path, name: &str) -> TestResult<PathBuf> {
    let spec = DocSpec {
        pages: vec![PageSpec::new("Scanned page image").with_image()],
        ..DocSpec::default()
    };
    write_in(dir, name, &build_bytes(&spec)?)
}

#[test]
fn ocr_and_langpack_help_and_grammar_mark_them_implemented() -> TestResult<()> {
    for verb in ["ocr", "langpack"] {
        let text = verb_help_text(verb).ok_or("missing help")?;
        assert!(text.contains("implemented in this build"), "{verb} help");
        assert!(text.contains("Examples:"), "{verb} examples");
        let (code, stdout, _stderr) = run(&argv(&[verb, "--help"]));
        assert_eq!(code, 0);
        assert!(stdout.contains(&format!("mpdfu {verb}")), "{stdout}");
        assert!(stdout.contains("--json"), "global flags in help: {stdout}");
    }
    let grammar = load_json(&Path::new(env!("CARGO_MANIFEST_DIR")).join("cli-grammar.json"))?;
    for verb in ["ocr", "langpack"] {
        let found = grammar["verbs"]
            .as_array()
            .ok_or("verbs")?
            .iter()
            .find(|item| item["verb"] == *verb)
            .ok_or("verb missing")?;
        assert_eq!(found["implemented"], true);
    }
    Ok(())
}

#[test]
fn ocr_dry_run_json_collision_and_missing_helper_exit_codes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = document(dir.path(), "scan.pdf")?;
    let (code, stdout, _) = run(&argv(&[
        "--json",
        "ocr",
        input.to_str().ok_or("path")?,
        "--dry-run",
        "--pages",
        "1",
    ]));
    assert_eq!(code, 0);
    let env = envelope(&stdout)?;
    let envelope_schema = load_json(&schema("envelope.json"))?;
    validate_against_schema(&envelope_schema, &env)?;
    validate_against_schema(&load_json(&schema("ocr-result.json"))?, &env["result"])?;
    assert_eq!(env["result"]["dry_run"], true);
    assert!(!dir.path().join("scan-ocr.pdf").exists());

    // An existing target is refused even in a dry run (exit 6).
    std::fs::write(dir.path().join("scan-ocr.pdf"), b"existing")?;
    let (code, _, _) = run(&argv(&[
        "--json",
        "ocr",
        input.to_str().ok_or("path")?,
        "--dry-run",
    ]));
    assert_eq!(code, 6);

    // A missing helper is a usage error with a clear diagnostic (exit 2).
    let (code, stdout, _) = run(&argv(&[
        "--json",
        "ocr",
        input.to_str().ok_or("path")?,
        "--helper",
        dir.path()
            .join("missing-helper.exe")
            .to_str()
            .ok_or("path")?,
        "--out",
        dir.path().join("fresh-ocr.pdf").to_str().ok_or("path")?,
    ]));
    assert_eq!(code, 2);
    let env = envelope(&stdout)?;
    let message = env["errors"][0]["message"].as_str().unwrap_or_default();
    assert!(message.to_ascii_lowercase().contains("helper"), "{message}");
    assert_eq!(std::fs::read(dir.path().join("scan-ocr.pdf"))?, b"existing");
    Ok(())
}

#[test]
fn langpack_install_list_remove_and_json_schema() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("packs");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&source)?;
    let mut pack = vec![0_u8; 2048];
    pack[..4].copy_from_slice(&[0x18, 0, 0, 0]);
    std::fs::write(source.join("fra.traineddata"), &pack)?;

    let (code, stdout, _) = run(&argv(&[
        "--json",
        "langpack",
        "install",
        "--dir",
        source.to_str().ok_or("path")?,
        "--config-dir",
        config.to_str().ok_or("path")?,
    ]));
    assert_eq!(code, 0);
    let env = envelope(&stdout)?;
    validate_against_schema(&load_json(&schema("langpack-result.json"))?, &env["result"])?;

    let (code, stdout, _) = run(&argv(&[
        "--json",
        "langpack",
        "list",
        "--config-dir",
        config.to_str().ok_or("path")?,
    ]));
    assert_eq!(code, 0);
    let env = envelope(&stdout)?;
    validate_against_schema(&load_json(&schema("langpack-result.json"))?, &env["result"])?;
    assert_eq!(env["result"]["packs"][0]["code"], "fra");

    let (code, _, _) = run(&argv(&[
        "langpack",
        "remove",
        "fra",
        "--config-dir",
        config.to_str().ok_or("path")?,
    ]));
    assert_eq!(code, 0);
    assert!(!config.join("tessdata").join("fra.traineddata").exists());

    let bad = dir.path().join("bad");
    std::fs::create_dir_all(&bad)?;
    std::fs::write(bad.join("bad.traineddata"), b"garbage")?;
    let (code, _, _) = run(&argv(&[
        "langpack",
        "install",
        "--dir",
        bad.to_str().ok_or("path")?,
        "--config-dir",
        config.to_str().ok_or("path")?,
    ]));
    assert_eq!(code, 2, "an invalid pack must fail with usage code");
    Ok(())
}

/// Image inputs plan `.pdf` outputs, and a requested language pack that is
/// not installed fails with an actionable usage error instead of silently
/// recognising in English.
#[test]
fn ocr_image_inputs_plan_pdf_outputs_and_missing_packs_fail() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let photo = dir.path().join("photo.png");
    std::fs::write(&photo, b"not needed for a dry run")?;
    let (code, stdout, _) = run(&argv(&[
        "--json",
        "ocr",
        photo.to_str().ok_or("path")?,
        "--dry-run",
    ]));
    assert_eq!(code, 0, "{stdout}");
    let env = envelope(&stdout)?;
    let outputs = env["outputs"].as_array().ok_or("outputs")?;
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    let expected = dir.path().join("photo-ocr.pdf");
    assert_eq!(
        outputs[0].as_str(),
        expected.to_str(),
        "image OCR output must be named <stem>-ocr.pdf"
    );

    let input = document(dir.path(), "pack-scan.pdf")?;
    let config = dir.path().join("config");
    let (code, stdout, _) = run(&argv(&[
        "--json",
        "ocr",
        input.to_str().ok_or("path")?,
        "--lang",
        "fra",
        "--config-dir",
        config.to_str().ok_or("path")?,
        "--out",
        dir.path().join("pack-ocr.pdf").to_str().ok_or("path")?,
    ]));
    assert_eq!(code, 2, "a missing pack is a usage error: {stdout}");
    let env = envelope(&stdout)?;
    let message = env["errors"][0]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("fra") && message.contains("langpack install"),
        "the error must name the language and the fix: {message}"
    );
    assert!(
        !dir.path().join("pack-ocr.pdf").exists(),
        "a failed run writes nothing"
    );
    Ok(())
}

#[test]
fn batch_runs_twenty_ocr_items_and_reports_statuses() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut args = vec![
        "batch".to_owned(),
        "--operation".to_owned(),
        "ocr".to_owned(),
    ];
    for index in 0..20 {
        let input = document(dir.path(), &format!("scan-{index:02}.pdf"))?;
        args.push("--input".to_owned());
        args.push(input.to_string_lossy().into_owned());
    }
    args.extend([
        "--cli-bin".to_owned(),
        env!("CARGO_BIN_EXE_mpdfu").to_owned(),
        "--dry-run".to_owned(),
        "--json".to_owned(),
    ]);
    let (code, stdout, _) = run(&args);
    assert_eq!(code, 0, "dry-run batch of 20 OCR items should succeed");
    let env = envelope(&stdout)?;
    assert_eq!(
        env["result"]["report"]["items"].as_array().map(Vec::len),
        Some(20)
    );
    Ok(())
}
