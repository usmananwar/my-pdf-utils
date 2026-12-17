//! Contract tests for the implemented `compress` and `redact` verbs.
//!
//! Fixtures are generated locally. Every assertion uses ground truth from
//! the fixture or from the bytes actually written, never the handler's own
//! report as its only evidence.

#![allow(
    dead_code,
    reason = "the shared support module exposes helpers used by other CLI test binaries"
)]

mod support;

use std::io::Cursor;
use std::path::{Path, PathBuf};

use mpdfu_cli::run_io;
use serde_json::Value;
use support::{
    DocSpec, PageSpec, TestResult, build_bytes, load_json, validate_against_schema, write_in,
};

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn run(args: &[String]) -> (u8, String, String) {
    let env_lookup = |_key: &str| None;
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

fn schema_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schemas")
        .join(name)
}

fn parse_envelope(stdout: &str) -> TestResult<Value> {
    Ok(serde_json::from_str(stdout)?)
}

fn image_fixture(dir: &Path) -> TestResult<PathBuf> {
    let spec = DocSpec {
        pages: vec![
            PageSpec::new("Compress body text").with_image(),
            PageSpec::new("Second page text"),
        ],
        ..DocSpec::default()
    };
    let bytes = build_bytes(&spec)?;
    write_in(dir, "report.pdf", &bytes)
}

#[test]
fn compress_profiles_text_json_schemas_and_exact_size_reporting() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = image_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let before = std::fs::read(&input)?;
    let compress_schema = load_json(&schema_path("compress-result.json"))?;
    for (profile, flag) in [
        ("screen", "--profile=screen"),
        ("ebook", "--profile=ebook"),
        ("printer", "--profile=printer"),
        ("custom", "--profile=custom"),
    ] {
        let output_arg = dir
            .path()
            .join(format!("{profile}-out.pdf"))
            .display()
            .to_string();
        let mut args = argv(&[
            "--json",
            "compress",
            input_arg.as_str(),
            flag,
            "--out",
            output_arg.as_str(),
        ]);
        if profile == "custom" {
            args.push("--dpi=200".to_owned());
            args.push("--quality=70".to_owned());
        }
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "{profile} stderr: {stderr}");
        let envelope = parse_envelope(&stdout)?;
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["exit_code"], 0);
        assert_eq!(envelope["command"], "compress");
        validate_against_schema(&compress_schema, &envelope["result"])?;
        assert_eq!(envelope["result"]["profile"], profile);
        assert_eq!(envelope["result"]["pages"], 2);
        let reported = envelope["result"]["output_bytes"].as_u64().unwrap_or(0);
        let output = PathBuf::from(envelope["result"]["output"].as_str().unwrap_or_default());
        let actual = std::fs::metadata(&output)?.len();
        assert_eq!(
            reported, actual,
            "reported size must equal actual for {profile}"
        );
        assert!(output.exists());
        assert_eq!(std::fs::read(&input)?, before, "input must not be mutated");
    }
    let (code, stdout, _) = run(&argv(&[
        "compress",
        input_arg.as_str(),
        "--profile",
        "ebook",
    ]));
    assert_eq!(code, 0);
    assert!(stdout.contains("compressed"));
    assert!(stdout.contains("bytes"));
    Ok(())
}

#[test]
fn printer_profile_does_not_downsample_images() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = image_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "compress",
        input_arg.as_str(),
        "--profile",
        "printer",
        "--out",
        dir.path().join("printer.pdf").to_string_lossy().as_ref(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    let output = PathBuf::from(envelope["result"]["output"].as_str().unwrap_or_default());
    let doc = lopdf::Document::load(&output)?;
    let mut image_sizes = Vec::new();
    for object in doc.objects.values() {
        if let Ok(stream) = object.as_stream() {
            if stream.dict.get(b"Subtype").and_then(|v| v.as_name()).ok()
                == Some(b"Image".as_slice())
            {
                let width = stream
                    .dict
                    .get(b"Width")
                    .and_then(lopdf::Object::as_i64)
                    .unwrap_or(0);
                let height = stream
                    .dict
                    .get(b"Height")
                    .and_then(lopdf::Object::as_i64)
                    .unwrap_or(0);
                image_sizes.push((width, height));
            }
        }
    }
    assert!(!image_sizes.is_empty(), "the fixture must carry an image");
    assert!(
        image_sizes.contains(&(2, 2)),
        "printer changed image geometry: {image_sizes:?}"
    );
    Ok(())
}

#[test]
fn compress_validates_options_and_protects_outputs() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = image_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    for args in [
        argv(&["compress", input_arg.as_str(), "--profile", "poster"]),
        argv(&["compress", input_arg.as_str(), "--profile", "custom"]),
        argv(&[
            "compress",
            input_arg.as_str(),
            "--profile=custom",
            "--dpi=10",
            "--quality=70",
        ]),
        argv(&[
            "compress",
            input_arg.as_str(),
            "--profile=ebook",
            "--dpi=300",
        ]),
        argv(&["compress", input_arg.as_str(), "--bogus"]),
    ] {
        let (code, _, _) = run(&args);
        assert_eq!(code, 2, "args {args:?}");
    }
    let existing = dir.path().join("report-compress.pdf");
    write_in(dir.path(), "report-compress.pdf", b"existing")?;
    let (code, _, _) = run(&argv(&["compress", input_arg.as_str()]));
    assert_eq!(code, 6, "collision must be refused");
    assert_eq!(std::fs::read(&existing)?, b"existing");
    let (code, _, _) = run(&argv(&[
        "compress",
        input_arg.as_str(),
        "--out",
        input_arg.as_str(),
        "--overwrite",
        "--yes",
    ]));
    assert_eq!(code, 2, "output must not name the input");
    Ok(())
}

#[test]
fn redact_requires_confirmation_validates_rects_and_writes_json() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = image_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let before = std::fs::read(&input)?;

    let (code, _, stderr) = run(&argv(&[
        "redact",
        input_arg.as_str(),
        "--rect=1,40,600,200,80",
    ]));
    assert_eq!(code, 2);
    assert!(stderr.contains("permanently removes"));

    for rect in ["1,2,3", "1,2,3,4,5,6", "9,2,3,4,5", "1,-2,3,4,5"] {
        let (code, _, _) = run(&argv(&[
            "--json",
            "redact",
            input_arg.as_str(),
            &format!("--rect={rect}"),
            "--yes",
        ]));
        assert_eq!(code, 2, "rect {rect}");
    }

    let redact_schema = load_json(&schema_path("redact-result.json"))?;
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "redact",
        input_arg.as_str(),
        "--rect=1,40,600,200,80",
        "--yes",
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    validate_against_schema(&redact_schema, &envelope["result"])?;
    assert_eq!(envelope["result"]["rectangles"], 1);
    assert_eq!(envelope["result"]["pages_redacted"][0], 1);
    let reported = envelope["result"]["output_bytes"].as_u64().unwrap_or(0);
    let output = PathBuf::from(envelope["result"]["output"].as_str().unwrap_or_default());
    assert_eq!(reported, std::fs::metadata(&output)?.len());
    assert_eq!(std::fs::read(&input)?, before, "input must not be mutated");

    // Dry run plans without writing and needs no confirmation.
    let (code, stdout, _) = run(&argv(&[
        "--json",
        "redact",
        input_arg.as_str(),
        "--rect=1,40,600,200,80",
        "--dry-run",
        "--out",
        dir.path()
            .join("planned-redact.pdf")
            .to_string_lossy()
            .as_ref(),
    ]));
    assert_eq!(code, 0);
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["planned"], true);
    let planned = PathBuf::from(envelope["result"]["output"].as_str().unwrap_or_default());
    assert!(!planned.exists(), "dry run must not write");
    Ok(())
}

#[test]
fn compress_and_redact_help_documents_all_flags() {
    for (verb, flags) in [
        ("compress", vec!["--profile", "--dpi", "--quality", "--out"]),
        (
            "redact",
            vec!["--rect", "--page", "--dpi", "--yes", "--out"],
        ),
    ] {
        let (code, stdout, _) = run(&argv(&[verb, "--help"]));
        assert_eq!(code, 0, "help for {verb}");
        for flag in flags {
            assert!(stdout.contains(flag), "{verb} help missing {flag}");
        }
    }
}
