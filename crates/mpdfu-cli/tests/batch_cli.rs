//! End-to-end tests for the real `mpdfu batch` verb.
//!
//! Every check here spawns the compiled binary and inspects real files:
//! outputs are reopened with the PDF reader, reports are parsed and schema-
//! checked, inputs are hashed before and after, and cancellation/fault paths
//! are verified against the process exit code and the file system. Fixtures
//! are generated at test time; no third-party documents are committed.

#[allow(dead_code)]
mod support;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{DocSpec, build_bytes, load_json, validate_against_schema, write_in};

type BoxResult<T> = Result<T, Box<dyn Error>>;

const SECRET_SENTINEL: &str = "sentinel-super-secret-batch-value";

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mpdfu")
}

fn string_args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[cfg(not(windows))]
use std::os::unix::process::ExitStatusExt;
#[cfg(windows)]
use std::os::windows::process::ExitStatusExt;

fn spawn(args: &[String], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(bin());
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    match command.output() {
        Ok(output) => output,
        Err(err) => Output {
            status: std::process::ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: format!("could not spawn the batch binary: {err}").into_bytes(),
        },
    }
}

fn run_with_env(parts: &[&str], env: &[(&str, &str)]) -> Output {
    let mut args = string_args(parts);
    if args.first().map(String::as_str) == Some("batch") {
        args.push("--cli-bin".to_owned());
        args.push(bin().to_owned());
    }
    spawn(&args, env)
}

fn run(parts: &[&str]) -> Output {
    run_with_env(parts, &[])
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn code(output: &Output) -> u8 {
    u8::try_from(output.status.code().unwrap_or(9)).unwrap_or(9)
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
}

fn fixture(dir: &Path, name: &str, pages: usize) -> BoxResult<PathBuf> {
    let spec = DocSpec {
        pages: (0..pages)
            .map(|_index| support::PageSpec::new("Batch page"))
            .collect(),
        ..DocSpec::default()
    };
    write_in(dir, name, &build_bytes(&spec)?)
}

fn batch_report(output: &Output) -> Value {
    json(output)["result"]["report"].clone()
}

fn rotate_job(inputs: &[&str], out: &Path, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "batch".to_owned(),
        "--operation".to_owned(),
        "rotate".to_owned(),
    ];
    for input in inputs {
        args.push("--input".to_owned());
        args.push((*input).to_owned());
    }
    args.extend(
        [
            "--arg",
            "--angle",
            "--arg",
            "90",
            "--arg",
            "{input}",
            "--out-dir",
        ]
        .iter()
        .map(|token| (*token).to_owned()),
    );
    args.push(out.to_string_lossy().into_owned());
    args.extend(extra.iter().map(|token| (*token).to_owned()));
    args
}

fn call(args: &[String], env: &[(&str, &str)]) -> Output {
    spawn(args, env)
}

// ---------------------------------------------------------------------------
// Help, grammar, and report schema
// ---------------------------------------------------------------------------

#[test]
fn batch_help_and_json_contract() -> BoxResult<()> {
    let output = run(&["batch", "--help"]);
    assert_eq!(code(&output), 0);
    assert!(err_text(&output).is_empty());
    let help = text(&output);
    for flag in [
        "--operation",
        "--input",
        "--input-add",
        "--arg",
        "--stop-on-error",
        "--report",
        "--cli-bin",
        "--cancel-file",
    ] {
        assert!(help.contains(flag), "batch help missing {flag}");
    }
    let grammar = load_json(&Path::new(env!("CARGO_MANIFEST_DIR")).join("cli-grammar.json"))?;
    let batch = grammar["verbs"]
        .as_array()
        .ok_or("grammar verbs missing")?
        .iter()
        .find(|verb| verb["verb"] == "batch")
        .ok_or("batch verb missing")?;
    assert_eq!(batch["implemented"], true);
    Ok(())
}

#[test]
fn batch_report_matches_committed_schema() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "schema.pdf", 2)?;
    let out = dir.path().join("out");
    let report_path = dir.path().join("batch-report.json");
    let args = rotate_job(
        &[input.to_string_lossy().as_ref()],
        &out,
        &["--report", report_path.to_string_lossy().as_ref(), "--json"],
    );
    let output = call(&args, &[]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    let schema =
        load_json(&Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/batch-result.json"))?;
    validate_against_schema(&schema, &batch_report(&output))?;
    let written = load_json(&report_path)?;
    assert_eq!(written, batch_report(&output));
    let envelope = json(&output);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["exit_code"], 0);
    assert_eq!(envelope["command"], "batch");
    assert_eq!(envelope["result"]["report"]["summary"]["ok"], 1);
    Ok(())
}

// ---------------------------------------------------------------------------
// Twenty mixed items across two real operations
// ---------------------------------------------------------------------------

#[test]
fn twenty_mixed_items_have_reopenable_outputs_and_correct_counts() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let rot_out = dir.path().join("rotated");
    let enc_out = dir.path().join("encrypted");
    let mut rotate_inputs: Vec<String> = Vec::new();
    let mut encrypt_inputs: Vec<String> = Vec::new();
    for index in 0..10 {
        rotate_inputs.push(
            fixture(dir.path(), &format!("rotate-{index}.pdf"), 2)?
                .to_string_lossy()
                .into_owned(),
        );
        encrypt_inputs.push(
            fixture(dir.path(), &format!("encrypt-{index}.pdf"), 2)?
                .to_string_lossy()
                .into_owned(),
        );
    }
    let rotate_refs: Vec<&str> = rotate_inputs.iter().map(String::as_str).collect();
    let args = rotate_job(&rotate_refs, &rot_out, &["--json", "--deterministic"]);
    let output = call(&args, &[]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    assert_eq!(batch_report(&output)["summary"]["ok"], 10);

    let mut enc_args: Vec<String> = vec![
        "batch".to_owned(),
        "--operation".to_owned(),
        "encrypt".to_owned(),
    ];
    for input in &encrypt_inputs {
        enc_args.push("--input".to_owned());
        enc_args.push(input.clone());
    }
    enc_args.extend(
        [
            "--arg",
            "--user-password",
            "--arg",
            "open",
            "--arg",
            "--owner-password",
            "--arg",
            "owner",
            "--arg",
            "{input}",
            "--out-dir",
        ]
        .iter()
        .map(|token| (*token).to_owned()),
    );
    enc_args.push(enc_out.to_string_lossy().into_owned());
    enc_args.push("--json".to_owned());
    let output = call(&enc_args, &[]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    assert_eq!(batch_report(&output)["summary"]["ok"], 10);

    let mut rotate_count = 0_usize;
    for entry in std::fs::read_dir(&rot_out)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("pdf") {
            continue;
        }
        let doc = lopdf::Document::load(&path)?;
        let pages = doc.get_pages();
        assert_eq!(pages.len(), 2);
        for id in pages.values() {
            let page = doc.get_object(*id)?;
            let page = page.as_dict()?;
            assert_eq!(
                page.get(b"Rotate")?.as_i64()?,
                90,
                "rotation in {}",
                path.display()
            );
        }
        rotate_count += 1;
    }
    assert_eq!(rotate_count, 10);

    let mut encrypted_count = 0_usize;
    for entry in std::fs::read_dir(&enc_out)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("pdf") {
            continue;
        }
        let doc = lopdf::Document::load(&path)?;
        assert!(
            doc.trailer.get(b"Encrypt").is_ok(),
            "encryption missing in {}",
            path.display()
        );
        encrypted_count += 1;
    }
    assert_eq!(encrypted_count, 10);
    Ok(())
}

// ---------------------------------------------------------------------------
// Failure policy, exit codes, and cancellation
// ---------------------------------------------------------------------------

#[test]
fn continue_on_error_reports_item_failure_and_exits_seven() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let good = fixture(dir.path(), "good.pdf", 1)?;
    let out = dir.path().join("out");
    let missing = dir.path().join("missing.pdf");
    let args = rotate_job(
        &[
            good.to_string_lossy().as_ref(),
            missing.to_string_lossy().as_ref(),
            good.to_string_lossy().as_ref(),
        ],
        &out,
        &["--json"],
    );
    let output = call(&args, &[]);
    assert_eq!(code(&output), 7);
    let report = batch_report(&output);
    assert_eq!(report["summary"]["ok"], 2);
    assert_eq!(report["summary"]["failed"], 1);
    assert_eq!(report["items"][1]["status"], "failed");
    assert!(
        report["items"][1]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("cannot read input")
    );
    assert_eq!(json(&output)["ok"], false);
    assert_eq!(
        json(&output)["errors"][0]["category"],
        "batch-partial-failure"
    );
    assert_eq!(
        std::fs::read_dir(&out)?.count(),
        2,
        "only successful items wrote outputs"
    );
    Ok(())
}

#[test]
fn stop_on_error_marks_later_items_cancelled() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let good = fixture(dir.path(), "good.pdf", 1)?;
    let missing = dir.path().join("missing.pdf");
    let out = dir.path().join("out");
    let args = rotate_job(
        &[
            good.to_string_lossy().as_ref(),
            missing.to_string_lossy().as_ref(),
            good.to_string_lossy().as_ref(),
            good.to_string_lossy().as_ref(),
        ],
        &out,
        &["--json", "--stop-on-error"],
    );
    let output = call(&args, &[]);
    assert_eq!(code(&output), 7);
    let report = batch_report(&output);
    assert_eq!(report["items"][0]["status"], "ok");
    assert_eq!(report["items"][1]["status"], "failed");
    assert_eq!(report["items"][2]["status"], "cancelled");
    assert_eq!(report["items"][3]["status"], "cancelled");
    assert_eq!(std::fs::read_dir(&out)?.count(), 1);
    Ok(())
}

#[test]
fn convert_usage_error_is_a_per_item_failure_not_a_fatal_error() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "stub.pdf", 1)?;
    let out = dir.path().join("out");
    let input_text = input.to_string_lossy();
    let out_text = out.to_string_lossy();
    let args = [
        "batch",
        "--operation",
        "convert",
        "--input",
        input_text.as_ref(),
        "--arg",
        "{input}",
        "--out-dir",
        out_text.as_ref(),
        "--json",
    ];
    let output = run(&args);
    assert_eq!(code(&output), 7);
    let report = batch_report(&output);
    assert_eq!(report["items"][0]["status"], "failed");
    assert!(
        report["items"][0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("unsupported convert target"),
        "the per-item error should describe the bad target format"
    );
    assert_eq!(std::fs::read_dir(&out)?.count(), 0);
    Ok(())
}

#[test]
fn cancellation_acknowledges_keeps_completed_items_and_removes_partial_work() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let mut inputs: Vec<String> = Vec::new();
    for index in 0..30 {
        inputs.push(
            fixture(dir.path(), &format!("cancel-{index}.pdf"), 2)?
                .to_string_lossy()
                .into_owned(),
        );
    }
    let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
    let out = dir.path().join("out");
    let cancel_file = dir.path().join("cancel.now");
    let mut args = rotate_job(&refs, &out, &["--json", "--cancel-file"]);
    args.push(cancel_file.to_string_lossy().into_owned());

    let cancelled_path = cancel_file.clone();
    let watched_out = out.clone();
    let watcher = thread::spawn(move || {
        // Wait until at least one item has committed before cancelling, so
        // "keep completed outputs" is exercised even on a loaded runner.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(4) {
            let has_output = std::fs::read_dir(&watched_out)
                .map(|entries| entries.count() > 0)
                .unwrap_or(false);
            if has_output {
                thread::sleep(Duration::from_millis(20));
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _created = std::fs::write(cancelled_path, b"stop");
    });
    let started = Instant::now();
    let output = call(&args, &[]);
    let elapsed = started.elapsed();
    let _joined = watcher.join();
    assert!(
        elapsed < Duration::from_secs(5),
        "cancellation took {elapsed:?}"
    );
    assert_eq!(code(&output), 8);
    let report = batch_report(&output);
    assert_eq!(report["cancelled"], true);
    let ok = report["summary"]["ok"].as_u64().unwrap_or(0);
    assert!(ok > 0, "completed outputs must be kept");
    let files = std::fs::read_dir(&out)?.count();
    assert_eq!(files as u64, ok, "only completed items leave files");
    // Every file left in the destination is a committed, numbered output;
    // no staged/partial file from the cancelled item can survive there.
    for entry in std::fs::read_dir(&out)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(
            name.starts_with(|character: char| character.is_ascii_digit())
                && name.ends_with("-rotate.pdf"),
            "unexpected leftover file: {name}"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Output safety and determinism
// ---------------------------------------------------------------------------

#[test]
fn dry_run_writes_nothing_but_reports_planned_outputs() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "dry.pdf", 1)?;
    let out = dir.path().join("must-not-exist");
    let report = dir.path().join("must-not-exist-report.json");
    let args = rotate_job(
        &[input.to_string_lossy().as_ref()],
        &out,
        &[
            "--json",
            "--dry-run",
            "--report",
            report.to_string_lossy().as_ref(),
        ],
    );
    let output = call(&args, &[]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    assert!(!out.exists());
    assert!(!report.exists());
    assert_eq!(batch_report(&output)["summary"]["ok"], 1);
    assert_eq!(
        batch_report(&output)["items"][0]["outputs"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );
    assert_eq!(json(&output)["outputs"].as_array().map_or(0, Vec::len), 1);
    Ok(())
}

#[test]
fn overwrite_is_refused_then_allowed_and_inputs_are_never_mutated() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "stable.pdf", 2)?;
    let before = std::fs::read(&input)?;
    let out = dir.path().join("out");
    let args = rotate_job(&[input.to_string_lossy().as_ref()], &out, &["--json"]);
    let first = call(&args, &[]);
    assert_eq!(code(&first), 0);
    let target = out.join("001_stable-rotate.pdf");
    let first_bytes = std::fs::read(&target)?;
    std::fs::write(&target, b"sentinel existing output")?;

    let second = call(&args, &[]);
    assert_eq!(code(&second), 7);
    assert_eq!(batch_report(&second)["summary"]["failed"], 1);
    assert_eq!(std::fs::read(&target)?, b"sentinel existing output");

    let mut overwrite_args = args.clone();
    overwrite_args.push("--overwrite".to_owned());
    let third = call(&overwrite_args, &[]);
    assert_eq!(code(&third), 0);
    assert_ne!(std::fs::read(&target)?, b"sentinel existing output");
    assert!(first_bytes.starts_with(b"%PDF"));
    assert_eq!(
        std::fs::read(&input)?,
        before,
        "inputs must stay byte-identical"
    );
    Ok(())
}

#[test]
fn identical_stems_from_different_directories_get_unique_names() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let first_dir = dir.path().join("a");
    let second_dir = dir.path().join("b");
    std::fs::create_dir_all(&first_dir)?;
    std::fs::create_dir_all(&second_dir)?;
    let first = fixture(&first_dir, "report.pdf", 1)?;
    let second = fixture(&second_dir, "report.pdf", 3)?;
    let out = dir.path().join("out");
    let args = rotate_job(
        &[
            first.to_string_lossy().as_ref(),
            second.to_string_lossy().as_ref(),
        ],
        &out,
        &["--json", "--deterministic"],
    );
    let output = call(&args, &[]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    let a = out.join("001_report-rotate.pdf");
    let b = out.join("002_report-rotate.pdf");
    assert!(a.is_file() && b.is_file());
    assert_eq!(lopdf::Document::load(&a)?.get_pages().len(), 1);
    assert_eq!(lopdf::Document::load(&b)?.get_pages().len(), 3);
    Ok(())
}

#[test]
fn deterministic_repeated_runs_produce_identical_bytes() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "det.pdf", 2)?;
    let out_a = dir.path().join("a");
    let out_b = dir.path().join("b");
    let args_a = rotate_job(
        &[input.to_string_lossy().as_ref()],
        &out_a,
        &["--json", "--deterministic"],
    );
    let args_b = rotate_job(
        &[input.to_string_lossy().as_ref()],
        &out_b,
        &["--json", "--deterministic"],
    );
    assert_eq!(code(&call(&args_a, &[])), 0);
    assert_eq!(code(&call(&args_b, &[])), 0);
    assert_eq!(
        std::fs::read(out_a.join("001_det-rotate.pdf"))?,
        std::fs::read(out_b.join("001_det-rotate.pdf"))?
    );
    Ok(())
}

#[test]
fn a_directory_at_the_target_path_leaves_no_partial_or_corrupt_output() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "fault.pdf", 1)?;
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out)?;
    let blocked = out.join("001_fault-rotate.pdf");
    std::fs::create_dir(&blocked)?;
    let args = rotate_job(&[input.to_string_lossy().as_ref()], &out, &["--json"]);
    let output = call(&args, &[]);
    assert_eq!(code(&output), 7);
    assert_eq!(batch_report(&output)["items"][0]["status"], "failed");
    assert!(blocked.is_dir(), "existing directory must be untouched");
    let files: Vec<PathBuf> = std::fs::read_dir(&out)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    assert!(
        files.is_empty(),
        "no partial outputs may be left: {files:?}"
    );
    Ok(())
}

#[test]
fn input_list_file_and_progress_lines_are_honoured() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let a = fixture(dir.path(), "list-a.pdf", 1)?;
    let b = fixture(dir.path(), "list-b.pdf", 1)?;
    let list = dir.path().join("inputs.txt");
    std::fs::write(
        &list,
        format!("# comment\n\n{}\n{}\n", a.display(), b.display()),
    )?;
    let out = dir.path().join("out");
    let list_text = list.to_string_lossy();
    let out_text = out.to_string_lossy();
    let args = [
        "batch",
        "--operation",
        "rotate",
        "--input-list",
        list_text.as_ref(),
        "--arg",
        "--angle",
        "--arg",
        "90",
        "--arg",
        "{input}",
        "--out-dir",
        out_text.as_ref(),
        "--json",
    ];
    let output = run(&args);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    assert_eq!(batch_report(&output)["summary"]["total"], 2);
    let progress = err_text(&output);
    assert!(
        progress.contains("[1/2]") && progress.contains("[2/2]"),
        "per-item lines: {progress}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Argument injection and secret hygiene
// ---------------------------------------------------------------------------

#[test]
fn malicious_filenames_are_data_only() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let weird_name = "--angle; touch PWNED-evil.pdf";
    let input = fixture(dir.path(), weird_name, 1)?;
    let out = dir.path().join("out");
    let args = rotate_job(&[input.to_string_lossy().as_ref()], &out, &["--json"]);
    let output = call(&args, &[]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    assert!(
        !dir.path().join("PWNED-evil.pdf").exists(),
        "no shell execution"
    );
    assert_eq!(std::fs::read_dir(&out)?.count(), 1);
    assert_eq!(
        json(&output)["inputs"][0].as_str(),
        Some(input.to_string_lossy().as_ref())
    );
    Ok(())
}

#[test]
fn secrets_never_appear_in_stdout_stderr_report_or_outputs() -> BoxResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path(), "secret.pdf", 1)?;
    let out = dir.path().join("out");
    let report = dir.path().join("secret-report.json");
    let input_text = input.to_string_lossy();
    let out_text = out.to_string_lossy();
    let report_text = report.to_string_lossy();
    let args = [
        "batch",
        "--operation",
        "encrypt",
        "--input",
        input_text.as_ref(),
        "--arg",
        "--user-password",
        "--arg",
        SECRET_SENTINEL,
        "--arg",
        "--owner-password",
        "--arg",
        "owner",
        "--arg",
        "{input}",
        "--out-dir",
        out_text.as_ref(),
        "--report",
        report_text.as_ref(),
        "--json",
    ];
    let output = run_with_env(&args, &[("MPDFU_PASSWORD", SECRET_SENTINEL)]);
    assert_eq!(code(&output), 0, "stderr: {}", err_text(&output));
    let report_text = std::fs::read_to_string(&report)?;
    let mut searchables = vec![text(&output), err_text(&output), report_text];
    for entry in std::fs::read_dir(&out)? {
        let bytes = std::fs::read(entry?.path())?;
        searchables.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    for (index, haystack) in searchables.iter().enumerate() {
        assert!(
            !haystack.contains(SECRET_SENTINEL),
            "secret leaked in stream {index}"
        );
    }
    Ok(())
}
