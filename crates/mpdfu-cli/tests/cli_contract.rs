//! End-to-end CLI contract tests: help/version, all 26 verbs, inspect
//! against generated fixtures, JSON envelope/schema validation,
//! stdout/stderr separation, the exit-code matrix, password
//! precedence, closed-stdin behaviour, dry-run/overwrite safety via a
//! contract handler, the grammar snapshot, and spawned-binary smokes.

mod support;

use std::error::Error;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mpdfu_cli::{
    IMPLEMENTED_VERBS, VERB_ORDER, all_handlers, grammar_json, run_io, run_io_with_handlers,
};
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{CommandFn, CommandInvocation, CommandOutcome, MpdfuError, VerbHandler};
use serde_json::Value;
use support::{
    FIXTURE_OWNER_PASSWORD, FIXTURE_USER_PASSWORD, FIXTURE_WRONG_PASSWORD, TestResult,
    encrypted_fixture_bytes, load_json, validate_against_schema, write_encrypted_fixture, write_in,
    write_rich_fixture,
};

type BoxResult<T> = Result<T, Box<dyn Error>>;

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn run_with(
    args: &[String],
    env: &[(&str, &str)],
    stdin: &[u8],
    tty: bool,
    handlers: Option<&[VerbHandler]>,
) -> (u8, String, String) {
    let env_lookup = |key: &str| {
        env.iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| (*value).to_owned())
    };
    let mut input = Cursor::new(stdin.to_vec());
    let mut stdout: Vec<u8> = Vec::new();
    let mut stderr: Vec<u8> = Vec::new();
    let code = match handlers {
        Some(handlers) => run_io_with_handlers(
            args,
            handlers,
            &env_lookup,
            &mut input,
            tty,
            &mut stdout,
            &mut stderr,
        ),
        None => run_io(args, &env_lookup, &mut input, tty, &mut stdout, &mut stderr),
    };
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn run(args: &[String]) -> (u8, String, String) {
    run_with(args, &[], b"", false, None)
}

fn handlers_replacing(verb: &str, handler: CommandFn) -> Vec<VerbHandler> {
    all_handlers()
        .into_iter()
        .map(|existing| {
            if existing.verb == verb {
                VerbHandler {
                    verb: existing.verb,
                    usage: existing.usage,
                    handler,
                }
            } else {
                existing
            }
        })
        .collect()
}

fn parse_envelope(stdout: &str) -> BoxResult<Value> {
    Ok(serde_json::from_str(stdout)?)
}

fn schema_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schemas")
        .join(name)
}

// ---------------------------------------------------------------------
// Help, version, unknown commands, and missing commands
// ---------------------------------------------------------------------

#[test]
fn root_help_lists_all_verbs_flags_and_exit_codes() {
    let (code, stdout, stderr) = run(&argv(&["--help"]));
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "help stderr: {stderr}");
    assert!(stdout.starts_with("mpdfu - offline PDF utility"));
    for verb in VERB_ORDER {
        assert!(stdout.contains(verb), "root help missing verb {verb}");
    }
    for flag in [
        "--out-dir",
        "--overwrite",
        "--dry-run",
        "--yes",
        "--json",
        "--quiet",
        "--verbose",
        "--deterministic",
        "--password",
        "--password-stdin",
        "--help",
        "--version",
    ] {
        assert!(stdout.contains(flag), "root help missing flag {flag}");
    }
    for code in 0..=9_u8 {
        assert!(
            stdout.contains(&format!("  {code} ")),
            "root help missing exit {code}"
        );
    }
}

#[test]
fn version_reports_package_version_and_build_info() {
    for args in [argv(&["--version"]), argv(&["-V"]), argv(&["version"])] {
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "args {args:?}");
        assert!(stderr.is_empty());
        let first = stdout.lines().next().unwrap_or_default();
        assert_eq!(first, "mpdfu 0.1.0");
        assert!(stdout.contains("commit:"), "build info: {stdout}");
    }
}

#[test]
fn every_verb_has_its_own_help() {
    for verb in VERB_ORDER {
        let (code, stdout, stderr) = run(&argv(&[verb, "--help"]));
        assert_eq!(code, 0, "verb {verb} help code, stderr: {stderr}");
        assert!(stderr.is_empty(), "verb {verb} help stderr");
        assert!(
            stdout.contains(&format!("mpdfu {verb} -")),
            "help title {verb}"
        );
        assert!(stdout.contains("Usage:"), "help usage {verb}");
        assert!(stdout.contains("--json"), "help globals {verb}");
        assert!(stdout.contains("Exit codes:"), "help exit codes {verb}");
        let (code, stdout, _) = run(&argv(&["help", verb]));
        assert_eq!(code, 0, "help subcommand for {verb}");
        assert!(stdout.contains(&format!("mpdfu {verb} -")));
    }
    let (_, inspect_help, _) = run(&argv(&["inspect", "--help"]));
    assert!(inspect_help.contains("implemented in this build"));
    assert!(inspect_help.contains("<INPUT>"));
    let (_, merge_help, _) = run(&argv(&["merge", "--help"]));
    assert!(merge_help.contains("implemented in this build"));
    assert!(merge_help.contains("--pages"));
    let (_, form_help, _) = run(&argv(&["form", "--help"]));
    assert!(form_help.contains("implemented in this build"));
    assert!(form_help.contains("SUBCOMMAND"));
    let (_, convert_help, _) = run(&argv(&["convert", "--help"]));
    assert!(convert_help.contains("Convert a document to another format"));
    assert!(convert_help.contains("pdfa"));
    assert!(convert_help.contains("--pdfa-profile"));
}

#[test]
fn missing_command_is_usage_in_text_and_json_modes() {
    let (code, stdout, stderr) = run(&argv(&[]));
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("Commands:"));
    assert!(stderr.contains("langpack"));

    let (code, stdout, stderr) = run(&argv(&["--json"]));
    assert_eq!(code, 2);
    assert!(stderr.is_empty());
    let envelope = parse_envelope(&stdout).unwrap_or_default();
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["command"], Value::Null);
    assert_eq!(envelope["exit_code"], 2);
    assert_eq!(envelope["errors"][0]["category"], "usage");
}

#[test]
fn unknown_command_and_flag_are_usage_errors() {
    let (code, stdout, stderr) = run(&argv(&["bogus"]));
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("unknown command 'bogus'"));

    let (code, stdout, stderr) = run(&argv(&["--json", "bogus"]));
    assert_eq!(code, 2);
    assert!(stderr.is_empty());
    let envelope = parse_envelope(&stdout).unwrap_or_default();
    assert_eq!(envelope["command"], Value::Null);
    assert_eq!(envelope["errors"][0]["category"], "usage");
    assert!(
        envelope["errors"][0]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("bogus")
    );

    for args in [
        argv(&["--bogus", "inspect", "a.pdf"]),
        argv(&["--out-dir"]),
        argv(&["--quiet", "--verbose", "inspect", "a.pdf"]),
    ] {
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 2, "args {args:?}");
        assert!(stdout.is_empty(), "args {args:?} stdout: {stdout}");
        assert!(stderr.contains("error:"), "args {args:?} stderr: {stderr}");
    }
    // A malformed `--json` still selects JSON mode for the envelope.
    let (code, stdout, stderr) = run(&argv(&["--json=true", "inspect", "a.pdf"]));
    assert_eq!(code, 2);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let envelope = parse_envelope(&stdout).unwrap_or_default();
    assert_eq!(envelope["errors"][0]["category"], "usage");
}

// ---------------------------------------------------------------------
// Unimplemented verbs
// ---------------------------------------------------------------------

#[test]
fn unimplemented_verbs_exit_2_in_text_mode() {
    for verb in VERB_ORDER {
        if IMPLEMENTED_VERBS.contains(verb) {
            continue;
        }
        let (code, stdout, stderr) = run(&argv(&[verb]));
        assert_eq!(code, 2, "stub verb {verb}");
        assert!(stdout.is_empty(), "stub verb {verb} stdout");
        assert!(
            stderr.contains("not implemented yet") && stderr.contains(verb),
            "stub verb {verb} stderr: {stderr}"
        );
    }
}

#[test]
fn unimplemented_verbs_emit_json_envelopes_before_and_after_the_verb() -> TestResult<()> {
    let envelope_schema = load_json(&schema_path("envelope.json"))?;
    for verb in VERB_ORDER {
        if IMPLEMENTED_VERBS.contains(verb) {
            continue;
        }
        for args in [argv(&["--json", verb]), argv(&[verb, "--json"])] {
            let (code, stdout, stderr) = run(&args);
            assert_eq!(code, 2, "args {args:?}");
            assert!(stderr.is_empty(), "args {args:?} stderr: {stderr}");
            let envelope = parse_envelope(&stdout)?;
            assert_eq!(envelope["ok"], false);
            assert_eq!(envelope["command"], *verb);
            assert_eq!(envelope["exit_code"], 2);
            assert_eq!(envelope["result"], Value::Null);
            assert_eq!(envelope["errors"][0]["category"], "usage");
            assert_eq!(envelope["errors"][0]["exit_code"], 2);
            assert!(
                envelope["errors"][0]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("not implemented yet")
            );
            validate_against_schema(&envelope_schema, &envelope)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// inspect: human and JSON against generated fixtures
// ---------------------------------------------------------------------

fn assert_rich_human(text: &str) {
    for expected in [
        "PDF version: 1.7",
        "Pages: 3",
        "Encrypted: no",
        "Signatures: present",
        "612x792 pt",
        "700x250 pt",
        "rotation 90",
        "Chapter 1",
        "Section 1.1",
        "Chapter 2",
        "name (Tx): Ada Lovelace",
        "data.txt",
        "text/plain",
        "Title: Rich Fixture",
        "Author: Fixture Author",
        "CustomKey: custom-value",
        "note text",
    ] {
        assert!(
            text.contains(expected),
            "inspect report missing {expected:?}"
        );
    }
}

#[test]
fn inspect_rich_fixture_human_matches_ground_truth() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_rich_fixture(dir.path())?;
    let path_arg = path.display().to_string();
    let (code, stdout, stderr) = run(&argv(&["inspect", path_arg.as_str()]));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty(), "inspect stderr: {stderr}");
    assert_rich_human(&stdout);
    Ok(())
}

#[test]
fn inspect_rich_fixture_json_matches_ground_truth_and_schemas() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_rich_fixture(dir.path())?;
    let path_arg = path.display().to_string();
    let (code, stdout, stderr) = run(&argv(&["--json", "inspect", path_arg.as_str()]));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty(), "json inspect stderr: {stderr}");
    // Stdout is exactly one JSON object (parsing the whole stream works).
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["command"], "inspect");
    assert_eq!(envelope["exit_code"], 0);
    assert_eq!(envelope["inputs"][0], path_arg);
    assert_eq!(envelope["outputs"], serde_json::json!([]));
    assert_eq!(envelope["errors"], serde_json::json!([]));

    let result = &envelope["result"];
    assert_eq!(result["page_count"], 3);
    assert_eq!(result["pdf_version"], "1.7");
    assert_eq!(result["linearized"], false);
    assert_eq!(result["tagged"], true);
    assert_eq!(result["encryption"]["encrypted"], false);
    assert_eq!(result["pages"][0]["width_points"].as_f64(), Some(612.0));
    assert_eq!(result["pages"][0]["height_points"].as_f64(), Some(792.0));
    assert_eq!(result["pages"][0]["rotation_degrees"], 0);
    assert_eq!(result["pages"][0]["annotation_count"], 3);
    // Page 2: crop box 250x700 rotated 90 degrees displays as 700x250.
    assert_eq!(result["pages"][1]["width_points"].as_f64(), Some(700.0));
    assert_eq!(result["pages"][1]["height_points"].as_f64(), Some(250.0));
    assert_eq!(result["pages"][1]["rotation_degrees"], 90);
    assert_eq!(result["pages"][1]["crop_box"]["x2"].as_f64(), Some(250.0));

    let titles: Vec<&str> = result["outlines"]
        .as_array()
        .map(|items| items.iter().filter_map(|e| e["title"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(titles, vec!["Chapter 1", "Section 1.1", "Chapter 2"]);
    assert_eq!(result["outlines"][1]["page_number"], 2);
    assert_eq!(result["outlines"][1]["level"], 2);

    let subtypes: Vec<&str> = result["annotations"]
        .as_array()
        .map(|items| items.iter().filter_map(|a| a["subtype"].as_str()).collect())
        .unwrap_or_default();
    assert!(subtypes.contains(&"Text"));
    assert!(subtypes.contains(&"Link"));
    assert!(subtypes.contains(&"Widget"));

    assert_eq!(result["form_fields"][0]["name"], "name");
    assert_eq!(result["form_fields"][0]["field_type"], "Tx");
    assert_eq!(result["form_fields"][0]["value"], "Ada Lovelace");
    assert_eq!(result["has_form"], true);
    assert_eq!(result["has_signatures"], true);

    assert_eq!(result["embedded_files"][0]["name"], "data.txt");
    assert_eq!(result["embedded_files"][0]["mime_type"], "text/plain");
    assert_eq!(result["metadata"]["title"], "Rich Fixture");
    assert_eq!(result["metadata"]["author"], "Fixture Author");
    assert_eq!(result["metadata"]["trapped"], "False");
    assert_eq!(result["metadata"]["custom"]["CustomKey"], "custom-value");

    let envelope_schema = load_json(&schema_path("envelope.json"))?;
    validate_against_schema(&envelope_schema, &envelope)?;
    let inspect_schema = load_json(&schema_path("inspect-result.json"))?;
    validate_against_schema(&inspect_schema, result)?;
    Ok(())
}

#[test]
fn inspect_minimal_fixture_human_and_json() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let bytes = support::build_bytes(&support::DocSpec::default())?;
    let path = write_in(dir.path(), "minimal.pdf", &bytes)?;
    let path_arg = path.display().to_string();

    let (code, stdout, _) = run(&argv(&["inspect", path_arg.as_str()]));
    assert_eq!(code, 0);
    assert!(stdout.contains("Pages: 1"), "report: {stdout}");
    assert!(stdout.contains("Title: Fixture Document"));

    let (code, stdout, _) = run(&argv(&["inspect", path_arg.as_str(), "--json"]));
    assert_eq!(code, 0);
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["page_count"], 1);
    assert_eq!(envelope["result"]["encryption"]["encrypted"], false);
    assert_eq!(envelope["result"]["has_signatures"], false);
    Ok(())
}

#[test]
fn inspect_missing_malformed_and_bad_usage_map_to_codes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let missing = dir.path().join("no-such-file.pdf");
    let missing_arg = missing.display().to_string();

    let (code, stdout, stderr) = run(&argv(&["inspect", missing_arg.as_str()]));
    assert_eq!(code, 3);
    assert!(stdout.is_empty());
    assert!(stderr.contains("no-such-file.pdf"), "stderr: {stderr}");

    let (code, stdout, stderr) = run(&argv(&["--json", "inspect", missing_arg.as_str()]));
    assert_eq!(code, 3);
    assert!(stderr.is_empty());
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["errors"][0]["category"], "input-unavailable");
    assert_eq!(envelope["errors"][0]["exit_code"], 3);
    assert_eq!(envelope["errors"][0]["file"], missing_arg);
    assert!(
        !envelope["errors"][0]["cause"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    );
    assert!(
        envelope["errors"][0]["next_step"]
            .as_str()
            .unwrap_or_default()
            .contains("check")
    );

    let garbage = write_in(dir.path(), "garbage.pdf", b"this is not a pdf at all")?;
    let garbage_arg = garbage.display().to_string();
    let (code, _, stderr) = run(&argv(&["inspect", garbage_arg.as_str()]));
    assert_eq!(code, 5, "stderr: {stderr}");
    let (code, stdout, _) = run(&argv(&["--json", "inspect", garbage_arg.as_str()]));
    assert_eq!(code, 5);
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["errors"][0]["category"], "unsupported-input");

    for args in [
        argv(&["inspect"]),
        argv(&["inspect", "a.pdf", "b.pdf"]),
        argv(&["inspect", "a.pdf", "--bogus"]),
    ] {
        let (code, stdout, _) = run(&args);
        assert_eq!(code, 2, "args {args:?}");
        assert!(stdout.is_empty());
    }
    Ok(())
}

#[test]
fn inspect_accepts_globals_in_any_position() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_rich_fixture(dir.path())?;
    let path_arg = path.display().to_string();
    for args in [
        argv(&["--json", "inspect", path_arg.as_str()]),
        argv(&["inspect", "--json", path_arg.as_str()]),
        argv(&["inspect", path_arg.as_str(), "--json"]),
        argv(&[
            "--out-dir",
            "ignored-out",
            "inspect",
            path_arg.as_str(),
            "--json",
            "--quiet",
        ]),
    ] {
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "args {args:?} stderr: {stderr}");
        let envelope = parse_envelope(&stdout)?;
        assert_eq!(envelope["result"]["page_count"], 3);
    }
    // --dry-run on the read-only verb reports a warning and writes nothing.
    let (code, stdout, stderr) = run(&argv(&["inspect", path_arg.as_str(), "--dry-run"]));
    assert_eq!(code, 0);
    assert!(stdout.contains("Pages: 3"));
    assert!(stderr.contains("dry-run"), "stderr: {stderr}");
    Ok(())
}

// ---------------------------------------------------------------------
// Passwords: precedence, prompt behaviour, secret hygiene
// ---------------------------------------------------------------------

#[test]
fn inspect_password_flag_and_env_open_encrypted_fixture() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_encrypted_fixture(dir.path())?;
    let path_arg = path.display().to_string();

    for args in [
        argv(&[
            "inspect",
            path_arg.as_str(),
            "--password",
            FIXTURE_USER_PASSWORD,
        ]),
        argv(&[
            "--password",
            FIXTURE_USER_PASSWORD,
            "inspect",
            path_arg.as_str(),
        ]),
        argv(&[
            "inspect",
            path_arg.as_str(),
            "--password",
            FIXTURE_OWNER_PASSWORD,
        ]),
    ] {
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "args {args:?} stderr: {stderr}");
        assert!(stdout.contains("Encrypted: yes"));
        assert!(stdout.contains("Pages: 2"));
        assert!(!stdout.contains(FIXTURE_USER_PASSWORD));
        assert!(!stderr.contains(FIXTURE_USER_PASSWORD));
    }

    let via_env = run_with(
        &argv(&["inspect", path_arg.as_str(), "--json"]),
        &[("MPDFU_PASSWORD", FIXTURE_USER_PASSWORD)],
        b"",
        false,
        None,
    );
    assert_eq!(via_env.0, 0, "env stderr: {}", via_env.2);
    let envelope = parse_envelope(&via_env.1)?;
    assert_eq!(envelope["result"]["encryption"]["encrypted"], true);
    assert_eq!(envelope["result"]["encryption"]["version"], 4);
    assert_eq!(envelope["result"]["encryption"]["revision"], 4);
    assert_eq!(envelope["result"]["page_count"], 2);
    Ok(())
}

#[test]
fn password_precedence_flag_beats_env_beats_stdin() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_encrypted_fixture(dir.path())?;
    let path_arg = path.display().to_string();
    let inspect = ["inspect", path_arg.as_str()];

    // Wrong flag wins over correct env -> password error (no fallback).
    let outcome = run_with(
        &argv(&[
            "inspect",
            path_arg.as_str(),
            "--password",
            FIXTURE_WRONG_PASSWORD,
        ]),
        &[("MPDFU_PASSWORD", FIXTURE_USER_PASSWORD)],
        b"",
        false,
        None,
    );
    assert_eq!(outcome.0, 4);

    // Correct env wins over wrong stdin password.
    let mut stdin_line = FIXTURE_WRONG_PASSWORD.as_bytes().to_vec();
    stdin_line.push(b'\n');
    let outcome = run_with(
        &argv(&["inspect", path_arg.as_str(), "--password-stdin"]),
        &[("MPDFU_PASSWORD", FIXTURE_USER_PASSWORD)],
        &stdin_line,
        false,
        None,
    );
    assert_eq!(outcome.0, 0, "stderr: {}", outcome.2);

    // stdin source alone: correct opens, wrong fails with exit 4.
    let mut good = FIXTURE_USER_PASSWORD.as_bytes().to_vec();
    good.push(b'\n');
    let outcome = run_with(
        &argv(&["inspect", path_arg.as_str(), "--password-stdin"]),
        &[],
        &good,
        false,
        None,
    );
    assert_eq!(outcome.0, 0, "stderr: {}", outcome.2);
    let outcome = run_with(
        &argv(&[inspect[0], inspect[1], "--password-stdin"]),
        &[],
        &stdin_line,
        false,
        None,
    );
    assert_eq!(outcome.0, 4);
    Ok(())
}

#[test]
fn password_prompt_only_on_a_terminal_and_never_leaks() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_encrypted_fixture(dir.path())?;
    let path_arg = path.display().to_string();

    // Non-TTY stdin carrying the right password is NOT read as a prompt.
    let mut good = FIXTURE_USER_PASSWORD.as_bytes().to_vec();
    good.push(b'\n');
    let (code, stdout, stderr) = run_with(
        &argv(&["inspect", path_arg.as_str()]),
        &[],
        &good,
        false,
        None,
    );
    assert_eq!(code, 4);
    assert!(stdout.is_empty());
    assert!(
        !stderr.contains("Password:"),
        "prompted on non-TTY: {stderr}"
    );
    assert!(!stderr.contains(FIXTURE_USER_PASSWORD));

    // TTY stdin prompts once, opens, and never echoes the secret.
    let (code, stdout, stderr) = run_with(
        &argv(&["inspect", path_arg.as_str()]),
        &[],
        &good,
        true,
        None,
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("Encrypted: yes"));
    assert!(stderr.contains("Password:"));
    assert!(!stderr.contains(FIXTURE_USER_PASSWORD));
    assert!(!stdout.contains(FIXTURE_USER_PASSWORD));

    // Closed stdin: no password, no prompt, no hang (exit 4).
    let (code, _, stderr) = run_with(
        &argv(&["inspect", path_arg.as_str()]),
        &[],
        b"",
        false,
        None,
    );
    assert_eq!(code, 4);
    assert!(!stderr.contains("Password:"));
    Ok(())
}

#[test]
fn wrong_password_errors_are_structured_and_secret_free() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_encrypted_fixture(dir.path())?;
    let path_arg = path.display().to_string();

    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "inspect",
        path_arg.as_str(),
        "--password",
        FIXTURE_WRONG_PASSWORD,
    ]));
    assert_eq!(code, 4);
    assert!(stderr.is_empty());
    assert!(!stdout.contains(FIXTURE_WRONG_PASSWORD));
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["errors"][0]["category"], "password");
    assert!(
        envelope["errors"][0]["file"]
            .as_str()
            .unwrap_or_default()
            .contains("encrypted.pdf")
    );
    assert!(
        envelope["errors"][0]["next_step"]
            .as_str()
            .unwrap_or_default()
            .contains("check the password")
    );

    // Missing password on a protected file is the same category.
    let (code, _, _) = run(&argv(&["inspect", path_arg.as_str()]));
    assert_eq!(code, 4);
    Ok(())
}

// ---------------------------------------------------------------------
// Exit-code matrix through injected contract handlers
// ---------------------------------------------------------------------

#[allow(
    clippy::unnecessary_wraps,
    reason = "the command-handler signature requires a Result return"
)]
fn contract_ok(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Ok(CommandOutcome::new("contract ok")
        .inputs(vec![PathBuf::from("in.pdf")])
        .data(serde_json::json!({"contract": true})))
}

fn contract_verification_negative(
    _invocation: &CommandInvocation,
) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::verification_negative(
        "no valid signature found",
    ))
}

fn contract_usage(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::usage("contract usage"))
}

fn contract_input(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::input_unavailable("in.pdf", "not found"))
}

fn contract_password(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::password_incorrect(Some(PathBuf::from(
        "in.pdf",
    ))))
}

fn contract_unsupported(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::unsupported("bad xref"))
}

fn contract_collision(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::output_collision("out.pdf"))
}

fn contract_batch(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::batch_partial_failure(2, 5))
}

fn contract_cancelled(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::cancelled("contract operation"))
}

fn contract_internal(_invocation: &CommandInvocation) -> mpdfu_runtime::Result<CommandOutcome> {
    Err(MpdfuError::internal("contract boom"))
}

#[test]
fn exit_code_matrix_covers_every_code_through_dispatch() -> TestResult<()> {
    // (verb replaced, handler, expected code, expected category)
    // Code 1 is proven here through the real dispatch + mapping path;
    // the future `verify` verb produces it by returning the runtime
    // verification-negative error when its check completes negatively.
    let cases: Vec<(&str, CommandFn, u8, &str)> = vec![
        (
            "verify",
            contract_verification_negative,
            1,
            "verification-negative",
        ),
        ("merge", contract_usage, 2, "usage"),
        ("inspect", contract_input, 3, "input-unavailable"),
        ("inspect", contract_password, 4, "password"),
        ("inspect", contract_unsupported, 5, "unsupported-input"),
        ("merge", contract_collision, 6, "output-collision"),
        ("batch", contract_batch, 7, "batch-partial-failure"),
        ("merge", contract_cancelled, 8, "cancelled"),
        ("merge", contract_internal, 9, "internal"),
    ];
    let envelope_schema = load_json(&schema_path("envelope.json"))?;
    for (verb, handler, expected_code, expected_category) in cases {
        let handlers = handlers_replacing(verb, handler);
        let (code, stdout, stderr) = run_with(
            &argv(&["--json", verb, "in.pdf"]),
            &[],
            b"",
            false,
            Some(&handlers),
        );
        assert_eq!(code, expected_code, "verb {verb} code, stderr: {stderr}");
        assert!(stderr.is_empty(), "verb {verb} stderr: {stderr}");
        let envelope = parse_envelope(&stdout)?;
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["command"], verb);
        assert_eq!(envelope["exit_code"], expected_code);
        assert_eq!(envelope["errors"][0]["category"], expected_category);
        assert_eq!(envelope["errors"][0]["exit_code"], expected_code);
        validate_against_schema(&envelope_schema, &envelope)?;
    }
    // And code 0 through the same path.
    let handlers = handlers_replacing("merge", contract_ok);
    let (code, stdout, _) = run_with(
        &argv(&["--json", "merge", "in.pdf"]),
        &[],
        b"",
        false,
        Some(&handlers),
    );
    assert_eq!(code, 0);
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["result"]["contract"], true);
    Ok(())
}

// ---------------------------------------------------------------------
// Dry-run / overwrite / naming through a contract handler
// ---------------------------------------------------------------------

fn contract_rotate_handler(
    invocation: &CommandInvocation,
) -> mpdfu_runtime::Result<CommandOutcome> {
    let context = &invocation.context;
    if invocation.args.len() != 1 && invocation.args.len() != 2 {
        return Err(MpdfuError::usage(
            "contract handler expects <INPUT> [OUTPUT]",
        ));
    }
    let input = PathBuf::from(&invocation.args[0]);
    let planned = if invocation.args.len() == 2 {
        let explicit = PathBuf::from(&invocation.args[1]);
        context.ensure_output_not_input(&input, &explicit)?;
        context.ensure_output_writable(&explicit)?
    } else {
        let planned = context.plan_output(&input, &Operation::Rotate)?;
        context.ensure_output_not_input(&input, &planned)?;
        planned
    };
    let planned_text = planned.display().to_string();
    if context.dry_run {
        return Ok(
            CommandOutcome::new(format!("dry-run: would write {planned_text}"))
                .inputs(vec![input])
                .outputs(vec![planned.clone()])
                .warning("dry-run: no files were written")
                .detail(format!("planned output: {planned_text}\n"))
                .data(serde_json::json!({
                    "planned": planned_text,
                    "written": "dry-run",
                    "deterministic": context.deterministic,
                })),
        );
    }
    let written = context.write_output(&planned, b"contract-output")?;
    Ok(CommandOutcome::new(format!("wrote {planned_text}"))
        .inputs(vec![input])
        .outputs(vec![planned.clone()])
        .detail(format!("output: {planned_text}\n"))
        .data(serde_json::json!({
            "planned": planned_text,
            "written": written.as_str(),
            "deterministic": context.deterministic,
        })))
}

fn contract_setup() -> TestResult<(tempfile::TempDir, PathBuf, PathBuf)> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("report.pdf");
    std::fs::write(&input, b"%PDF-input-bytes")?;
    let existing = dir.path().join("report-rotate.pdf");
    std::fs::write(&existing, b"old output")?;
    Ok((dir, input, existing))
}

fn run_contract(args: &[String], handlers: &[VerbHandler]) -> (u8, String, String) {
    run_with(args, &[], b"", false, Some(handlers))
}

#[test]
fn contract_collision_refuses_without_overwrite_and_yes_does_not_bypass() -> TestResult<()> {
    let (_dir, input, existing) = contract_setup()?;
    let handlers = handlers_replacing("rotate", contract_rotate_handler);
    let input_arg = input.display().to_string();

    let (code, stdout, stderr) = run_contract(&argv(&["rotate", input_arg.as_str()]), &handlers);
    assert_eq!(code, 6, "stderr: {stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("already exists"), "stderr: {stderr}");
    assert_eq!(std::fs::read(&existing)?, b"old output");

    // --yes alone never enables overwriting.
    let (code, _, _) = run_contract(&argv(&["rotate", input_arg.as_str(), "--yes"]), &handlers);
    assert_eq!(code, 6);
    assert_eq!(std::fs::read(&existing)?, b"old output");

    // --overwrite replaces atomically.
    let (code, stdout, stderr) = run_contract(
        &argv(&["rotate", input_arg.as_str(), "--overwrite"]),
        &handlers,
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("report-rotate.pdf"));
    assert_eq!(std::fs::read(&existing)?, b"contract-output");
    Ok(())
}

#[test]
fn contract_dry_run_writes_nothing_in_text_and_json_modes() -> TestResult<()> {
    let (dir, input, existing) = contract_setup()?;
    let handlers = handlers_replacing("rotate", contract_rotate_handler);
    let input_arg = input.display().to_string();

    // Dry-run with overwrite planned against the existing file.
    let (code, stdout, stderr) = run_contract(
        &argv(&["rotate", input_arg.as_str(), "--overwrite", "--dry-run"]),
        &handlers,
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("report-rotate.pdf"));
    assert!(stderr.contains("dry-run"), "stderr: {stderr}");
    assert_eq!(std::fs::read(&existing)?, b"old output");

    // Dry-run without overwrite against a fresh target name reports the
    // planned output and creates nothing.
    let fresh_input = dir.path().join("fresh.pdf");
    std::fs::write(&fresh_input, b"%PDF-fresh")?;
    let fresh_arg = fresh_input.display().to_string();
    let (code, stdout, stderr) = run_contract(
        &argv(&[
            "--json",
            "rotate",
            fresh_arg.as_str(),
            "--dry-run",
            "--deterministic",
        ]),
        &handlers,
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert!(
        envelope["outputs"][0]
            .as_str()
            .unwrap_or_default()
            .ends_with("fresh-rotate.pdf")
    );
    assert_eq!(envelope["result"]["written"], "dry-run");
    assert_eq!(envelope["result"]["deterministic"], true);
    assert!(!dir.path().join("fresh-rotate.pdf").exists());

    // Dry-run still reports a collision without --overwrite.
    let (code, _, _) = run_contract(
        &argv(&["rotate", input_arg.as_str(), "--dry-run"]),
        &handlers,
    );
    assert_eq!(code, 6);
    assert_eq!(std::fs::read(&existing)?, b"old output");
    Ok(())
}

#[test]
fn contract_handler_refuses_to_overwrite_its_input_and_honours_out_dir() -> TestResult<()> {
    let (dir, input, _existing) = contract_setup()?;
    let handlers = handlers_replacing("rotate", contract_rotate_handler);
    let input_arg = input.display().to_string();

    // Explicit output naming the input itself: refused (usage) even
    // with --overwrite --yes, and the input is unchanged.
    let (code, _, stderr) = run_contract(
        &argv(&[
            "rotate",
            input_arg.as_str(),
            input_arg.as_str(),
            "--overwrite",
            "--yes",
        ]),
        &handlers,
    );
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("must differ from input"));
    assert_eq!(std::fs::read(&input)?, b"%PDF-input-bytes");

    // --out-dir relocates the planned output.
    let out_dir = dir.path().join("outputs");
    std::fs::create_dir_all(&out_dir)?;
    let out_arg = out_dir.display().to_string();
    let (code, stdout, stderr) = run_contract(
        &argv(&["rotate", input_arg.as_str(), "--out-dir", out_arg.as_str()]),
        &handlers,
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let written = out_dir.join("report-rotate.pdf");
    assert!(written.is_file(), "stdout: {stdout}");
    assert_eq!(std::fs::read(&written)?, b"contract-output");
    Ok(())
}

// ---------------------------------------------------------------------
// Verbose / quiet behaviour and stream separation
// ---------------------------------------------------------------------

#[test]
fn verbose_logs_go_to_stderr_and_quiet_keeps_the_result() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_rich_fixture(dir.path())?;
    let path_arg = path.display().to_string();

    let (code, stdout, stderr) = run(&argv(&[
        "--verbose",
        "--json",
        "inspect",
        path_arg.as_str(),
    ]));
    assert_eq!(code, 0);
    assert!(stderr.contains("mpdfu inspect"), "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["page_count"], 3);

    let (code, stdout, stderr) = run(&argv(&["--quiet", "inspect", path_arg.as_str()]));
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "quiet stderr: {stderr}");
    assert!(stdout.contains("Pages: 3"));
    Ok(())
}

// ---------------------------------------------------------------------
// Grammar snapshot and schema files
// ---------------------------------------------------------------------

#[test]
fn grammar_snapshot_matches_the_generated_contract() -> TestResult<()> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let committed = load_json(&manifest_dir.join("cli-grammar.json"))?;
    assert_eq!(committed, grammar_json());

    let verbs = committed["verbs"].as_array().cloned().unwrap_or_default();
    let names: Vec<&str> = verbs.iter().filter_map(|v| v["verb"].as_str()).collect();
    assert_eq!(names, VERB_ORDER.to_vec());
    for verb in &verbs {
        let expected_implemented =
            IMPLEMENTED_VERBS.contains(&verb["verb"].as_str().unwrap_or_default());
        assert_eq!(verb["implemented"], expected_implemented, "verb {verb}");
    }
    let flags = committed["global_flags"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let flag_names: Vec<&str> = flags.iter().filter_map(|f| f["name"].as_str()).collect();
    assert_eq!(
        flag_names,
        vec![
            "--out-dir",
            "--overwrite",
            "--dry-run",
            "--yes",
            "--json",
            "--quiet",
            "--verbose",
            "--deterministic",
            "--password",
            "--password-stdin",
            "--help",
            "--version",
        ]
    );
    let codes: Vec<u64> = committed["exit_codes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| entry["code"].as_u64())
        .collect();
    assert_eq!(codes, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(
        committed["password_precedence"],
        serde_json::json!([
            "--password flag",
            "MPDFU_PASSWORD environment variable",
            "--password-stdin",
            "interactive TTY prompt",
        ])
    );
    Ok(())
}

#[test]
fn schema_validator_rejects_mutated_instances() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = write_rich_fixture(dir.path())?;
    let path_arg = path.display().to_string();
    let (code, stdout, _) = run(&argv(&["--json", "inspect", path_arg.as_str()]));
    assert_eq!(code, 0);
    let envelope = parse_envelope(&stdout)?;
    let envelope_schema = load_json(&schema_path("envelope.json"))?;
    let inspect_schema = load_json(&schema_path("inspect-result.json"))?;

    // Sanity: the real outputs validate.
    validate_against_schema(&envelope_schema, &envelope)?;
    validate_against_schema(&inspect_schema, &envelope["result"])?;

    let mut mutated = envelope.clone();
    if let Some(object) = mutated.as_object_mut() {
        object.remove("ok");
    }
    assert!(validate_against_schema(&envelope_schema, &mutated).is_err());

    let mut mutated = envelope.clone();
    mutated["schema_version"] = serde_json::json!(99);
    assert!(validate_against_schema(&envelope_schema, &mutated).is_err());

    let mut mutated = envelope.clone();
    mutated["extra"] = serde_json::json!(true);
    assert!(validate_against_schema(&envelope_schema, &mutated).is_err());

    let mut mutated_result = envelope["result"].clone();
    if let Some(object) = mutated_result.as_object_mut() {
        object.remove("page_count");
    }
    assert!(validate_against_schema(&inspect_schema, &mutated_result).is_err());

    let mut mutated_result = envelope["result"].clone();
    mutated_result["page_count"] = serde_json::json!("three");
    assert!(validate_against_schema(&inspect_schema, &mutated_result).is_err());
    Ok(())
}

// ---------------------------------------------------------------------
// Spawned binary smokes (including closed stdin)
// ---------------------------------------------------------------------

fn spawn(args: &[String]) -> BoxResult<(i32, String, String)> {
    let output = Command::new(env!("CARGO_BIN_EXE_mpdfu"))
        .args(args)
        .env_remove("MPDFU_PASSWORD")
        .stdin(Stdio::null())
        .output()?;
    Ok((
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

#[test]
fn binary_help_version_and_every_verb_help() -> TestResult<()> {
    let (code, stdout, _) = spawn(&argv(&["--version"]))?;
    assert_eq!(code, 0);
    assert!(stdout.starts_with("mpdfu 0.1.0"));

    let (code, stdout, _) = spawn(&argv(&["--help"]))?;
    assert_eq!(code, 0);
    for verb in VERB_ORDER {
        assert!(stdout.contains(verb), "binary help missing {verb}");
        let (code, stdout, _) = spawn(&argv(&[verb, "--help"]))?;
        assert_eq!(code, 0, "binary help for {verb}");
        assert!(stdout.contains(&format!("mpdfu {verb} -")));
    }
    Ok(())
}

#[test]
fn binary_inspect_fixtures_and_closed_stdin() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let rich = write_rich_fixture(dir.path())?;
    let encrypted = write_encrypted_fixture(dir.path())?;
    let rich_arg = rich.display().to_string();
    let encrypted_arg = encrypted.display().to_string();

    let (code, stdout, stderr) = spawn(&argv(&["inspect", rich_arg.as_str(), "--json"]))?;
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["page_count"], 3);

    let (code, stdout, _) = spawn(&argv(&["inspect", rich_arg.as_str()]))?;
    assert_eq!(code, 0);
    assert!(stdout.contains("Pages: 3"));

    // Encrypted input with stdin closed (null): must exit 4 promptly,
    // with no prompt text and no password material anywhere.
    let (code, stdout, stderr) = spawn(&argv(&["inspect", encrypted_arg.as_str()]))?;
    assert_eq!(code, 4, "stderr: {stderr}");
    assert!(stdout.is_empty());
    assert!(!stderr.contains("Password:"));
    assert!(!stderr.contains(FIXTURE_USER_PASSWORD));

    // A stub verb through the real binary.
    let (code, stdout, stderr) = spawn(&argv(&["--json", "merge"]))?;
    assert_eq!(code, 2);
    assert!(stderr.is_empty());
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["errors"][0]["category"], "usage");

    // Sanity: the encrypted fixture bytes exist for the checks above.
    let bytes = encrypted_fixture_bytes()?;
    assert!(!bytes.is_empty());
    assert_ne!(FIXTURE_OWNER_PASSWORD, FIXTURE_USER_PASSWORD);
    Ok(())
}

// ---------------------------------------------------------------------
// Page tools: real verbs end to end
// ---------------------------------------------------------------------

#[test]
fn page_verbs_run_end_to_end_on_generated_fixtures() -> TestResult<()> {
    use mpdfu_engine::PdfEngine;

    fn inspect(path: &Path) -> TestResult<mpdfu_engine::DocumentInfo> {
        Ok(PdfEngine::new().inspect_document(path)?)
    }

    let dir = tempfile::tempdir()?;
    let rich = write_rich_fixture(dir.path())?;
    let rich_arg = rich.display().to_string();

    // merge: two range subsections of one document plus a blank page.
    let (code, stdout, stderr) = run(&argv(&[
        "merge",
        rich_arg.as_str(),
        "--pages",
        "1",
        rich_arg.as_str(),
        "--pages",
        "3",
        "--blank-pages",
        "1",
        "--out",
        "merged",
    ]));
    assert_eq!(code, 0, "merge stderr: {stderr}");
    assert!(stdout.contains("merged-merge.pdf"), "stdout: {stdout}");
    let merged = dir.path().join("merged-merge.pdf");
    assert_eq!(inspect(&merged)?.page_count, 3);

    // split: bookmark level 1 starts a part at pages 1 and 3.
    let (code, _, stderr) = run(&argv(&[
        "split",
        rich_arg.as_str(),
        "--bookmark-level",
        "1",
        "--out",
        "parts",
    ]));
    assert_eq!(code, 0, "split stderr: {stderr}");
    assert!(dir.path().join("parts-split-001.pdf").is_file());
    assert!(dir.path().join("parts-split-002.pdf").is_file());

    // extract: separate continuous series, JSON envelope.
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "extract",
        rich_arg.as_str(),
        "--pages",
        "1,3",
        "--separate",
        "--out",
        "series",
    ]));
    assert_eq!(code, 0, "extract stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["ok"], true);
    assert_eq!(
        envelope["result"]["parts"].as_array().map(Vec::len),
        Some(2)
    );

    // rotate: delta mode across every page.
    let (code, _, stderr) = run(&argv(&[
        "rotate",
        rich_arg.as_str(),
        "--angle",
        "90",
        "--mode",
        "delta",
    ]));
    assert_eq!(code, 0, "rotate stderr: {stderr}");
    let rotated = inspect(&dir.path().join("rich-rotate.pdf"))?;
    assert_eq!(rotated.pages[0].rotation_degrees, 90);
    assert_eq!(rotated.pages[1].rotation_degrees, 180);

    // mix: interleave the fixture with itself.
    let (code, _, stderr) = run(&argv(&[
        "mix",
        rich_arg.as_str(),
        rich_arg.as_str(),
        "--out",
        "mixed",
    ]));
    assert_eq!(code, 0, "mix stderr: {stderr}");
    assert_eq!(inspect(&dir.path().join("mixed-mix.pdf"))?.page_count, 6);

    // encrypted input: password required, then supplied.
    let encrypted = write_encrypted_fixture(dir.path())?;
    let encrypted_arg = encrypted.display().to_string();
    let (code, _, _) = run(&argv(&["extract", encrypted_arg.as_str(), "--pages", "1"]));
    assert_eq!(code, 4);
    let (code, _, stderr) = run(&argv(&[
        "extract",
        encrypted_arg.as_str(),
        "--pages",
        "1",
        "--password",
        FIXTURE_USER_PASSWORD,
        "--out",
        "unlocked",
    ]));
    assert_eq!(code, 0, "password extract stderr: {stderr}");
    assert!(dir.path().join("unlocked-extract-001.pdf").is_file());
    Ok(())
}

#[test]
fn every_page_verb_speaks_json_and_honours_out_dir() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let rich = write_rich_fixture(dir.path())?;
    let rich_arg = rich.display().to_string();
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir)?;
    let out_arg = out_dir.display().to_string();
    let cases: Vec<Vec<String>> = vec![
        argv(&[
            "--json",
            "merge",
            rich_arg.as_str(),
            "--pages",
            "1-2",
            "--out-dir",
            out_arg.as_str(),
            "--out",
            "m",
        ]),
        argv(&[
            "--json",
            "split",
            rich_arg.as_str(),
            "--every",
            "2",
            "--out-dir",
            out_arg.as_str(),
            "--out",
            "s",
        ]),
        argv(&[
            "--json",
            "extract",
            rich_arg.as_str(),
            "--pages",
            "1-3",
            "--out-dir",
            out_arg.as_str(),
            "--out",
            "e",
        ]),
        argv(&[
            "--json",
            "rotate",
            rich_arg.as_str(),
            "--angle",
            "90",
            "--out-dir",
            out_arg.as_str(),
        ]),
        argv(&[
            "--json",
            "mix",
            rich_arg.as_str(),
            rich_arg.as_str(),
            "--out-dir",
            out_arg.as_str(),
            "--out",
            "x",
        ]),
    ];
    for args in cases {
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "args {args:?} stderr: {stderr}");
        let envelope = parse_envelope(&stdout)?;
        assert_eq!(envelope["ok"], true, "args {args:?}");
        let outputs = envelope["outputs"].as_array().ok_or("missing outputs")?;
        assert!(!outputs.is_empty(), "args {args:?}");
        for output in outputs {
            let path = PathBuf::from(output.as_str().unwrap_or_default());
            assert!(path.starts_with(&out_dir), "{path:?} not under {out_dir:?}");
            assert!(path.is_file(), "{path:?}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Forms: real `form` subcommands end to end
// ---------------------------------------------------------------------

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end walk through inspect, fill, export, import, flatten, and help"
)]
fn form_verb_inspects_fills_and_flattens_with_json_contracts() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let rich = write_rich_fixture(dir.path())?;
    let rich_arg = rich.display().to_string();
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir)?;
    let out_arg = out_dir.display().to_string();
    let form_schema = load_json(&schema_path("form-result.json"))?;

    // inspect: the rich fixture has one text field named "name".
    let (code, stdout, stderr) = run(&argv(&["--json", "form", "inspect", rich_arg.as_str()]));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty());
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["command"], "form");
    assert_eq!(envelope["inputs"][0], rich_arg.as_str());
    validate_against_schema(&form_schema, &envelope["result"])?;
    let names: Vec<&str> = envelope["result"]["fields"]
        .as_array()
        .ok_or("fields")?
        .iter()
        .filter_map(|field| field["name"].as_str())
        .collect();
    assert!(names.contains(&"name"), "fields: {names:?}");

    // fill: writes the deterministic <stem>-form.pdf into --out-dir.
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "form",
        "fill",
        rich_arg.as_str(),
        "--set",
        "name=Grace Hopper",
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    validate_against_schema(&form_schema, &envelope["result"])?;
    assert_eq!(envelope["result"]["subcommand"], "fill");
    assert_eq!(envelope["result"]["written"], "written");
    let filled = out_dir.join("rich-form.pdf");
    assert!(filled.is_file(), "expected {filled:?}");
    let (code, stdout, _) = run(&argv(&[
        "--json",
        "form",
        "inspect",
        filled.display().to_string().as_str(),
    ]));
    assert_eq!(code, 0);
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["fields"][0]["value"], "Grace Hopper");

    // export then import round trip through the real CLI.
    let data = out_dir.join("fields.json");
    let data_arg = data.display().to_string();
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "form",
        "export",
        filled.display().to_string().as_str(),
        "--format",
        "json",
        "--data-out",
        data_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["format"], "json");
    assert!(data.is_file());
    let imported = out_dir.join("imported.pdf");
    let imported_arg = imported.display().to_string();
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "form",
        "import",
        rich_arg.as_str(),
        "--data",
        data_arg.as_str(),
        "--out",
        imported_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(
        envelope["result"]["mismatch"]["applied"],
        serde_json::json!(["name"])
    );
    assert!(imported.is_file());

    // flatten the filled copy: zero interactive fields afterwards.
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "form",
        "flatten",
        filled.display().to_string().as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["fields_after"], 0);
    assert!(
        envelope["result"]["widgets_flattened"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );

    // Subcommand help and usage errors.
    let (code, stdout, _) = run(&argv(&["form", "help", "fill"]));
    assert_eq!(code, 0);
    assert!(stdout.contains("mpdfu form fill"));
    let (code, _, stderr) = run(&argv(&["form"]));
    assert_eq!(code, 2);
    assert!(stderr.contains("subcommand"));
    let (code, _, _) = run(&argv(&["form", "bogus"]));
    assert_eq!(code, 2);
    Ok(())
}

// ---------------------------------------------------------------------
// Insert verbs
// ---------------------------------------------------------------------

#[test]
fn insert_verbs_honour_json_out_dir_and_dry_run() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let input_bytes = std::fs::read(&input)?;
    let out = tempfile::tempdir()?;
    let out_arg = out.path().display().to_string();
    let cfg = dir.path().join("cfg");
    let cfg_arg = cfg.display().to_string();

    // Text mode: watermark into --out-dir.
    let (code, stdout, stderr) = run(&argv(&[
        "watermark",
        input_arg.as_str(),
        "--text",
        "CLI",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("watermarked"), "stdout: {stdout}");
    let output = out.path().join("rich-watermark.pdf");
    assert!(output.is_file(), "{} must exist", output.display());
    assert_eq!(std::fs::read(&input)?, input_bytes, "input untouched");

    // JSON mode: page numbers validate against both schemas.
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "page-numbers",
        input_arg.as_str(),
        "--format",
        "{page}/{pages}",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    let envelope_schema = load_json(&schema_path("envelope.json"))?;
    validate_against_schema(&envelope_schema, &envelope)?;
    let insert_schema = load_json(&schema_path("insert-result.json"))?;
    validate_against_schema(&insert_schema, &envelope["result"])?;
    assert_eq!(envelope["result"]["tool"], "page-numbers");
    assert_eq!(envelope["result"]["planned"], false);

    // Dry run: planned output, nothing written.
    let dry_target = out.path().join("rich-header-footer.pdf");
    let (code, stdout, _stderr) = run(&argv(&[
        "--json",
        "--dry-run",
        "header-footer",
        input_arg.as_str(),
        "--footer",
        "{page}",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0);
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["planned"], true);
    assert!(!dry_target.exists(), "dry run must not write");
    Ok(())
}

#[test]
fn insert_verbs_refuse_collisions_and_keep_error_codes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let out = tempfile::tempdir()?;
    let out_arg = out.path().display().to_string();
    let cfg = dir.path().join("cfg");
    let cfg_arg = cfg.display().to_string();

    // First run creates the deterministic output.
    let (code, _stdout, stderr) = run(&argv(&[
        "watermark",
        input_arg.as_str(),
        "--text",
        "CLI",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");

    // Collision: the output exists, so a second run exits 6 ...
    let (code, _stdout, stderr) = run(&argv(&[
        "watermark",
        input_arg.as_str(),
        "--text",
        "CLI",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 6, "stderr: {stderr}");
    // ... and --overwrite allows it.
    let (code, _stdout, stderr) = run(&argv(&[
        "--overwrite",
        "watermark",
        input_arg.as_str(),
        "--text",
        "CLI",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");

    // Usage and input errors keep their documented codes.
    let (code, _stdout, _stderr) = run(&argv(&[
        "watermark",
        input_arg.as_str(),
        "--text",
        "CLI",
        "--pages",
        "99",
        "--overwrite",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 2);
    let (code, _stdout, _stderr) = run(&argv(&[
        "watermark",
        "definitely-missing-input.pdf",
        "--text",
        "CLI",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 3);
    Ok(())
}

#[test]
fn insert_and_flatten_verbs_run_through_the_binary_contract() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let out = tempfile::tempdir()?;
    let out_arg = out.path().display().to_string();
    let cfg = dir.path().join("cfg");
    let cfg_arg = cfg.display().to_string();

    let (code, _stdout, stderr) = run(&argv(&[
        "insert",
        "pages",
        input_arg.as_str(),
        "--source",
        input_arg.as_str(),
        "--source-pages",
        "1",
        "--position",
        "start",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let inserted = out.path().join("rich-insert.pdf");
    assert!(inserted.is_file());

    let (code, _stdout, stderr) = run(&argv(&[
        "insert",
        "link",
        input_arg.as_str(),
        "--url",
        "https://example.com",
        "--region",
        "40,700,180,20",
        "--overwrite",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let linked = out.path().join("rich-insert.pdf");

    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "flatten",
        linked.display().to_string().as_str(),
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["tool"], "flatten");
    let insert_schema = load_json(&schema_path("insert-result.json"))?;
    validate_against_schema(&insert_schema, &envelope["result"])?;
    assert!(out.path().join("rich-insert-flatten.pdf").is_file());

    let (code, _stdout, stderr) = run(&argv(&[
        "insert",
        "link",
        input_arg.as_str(),
        "--url",
        "javascript:alert(1)",
        "--region",
        "40,700,180,20",
        "--overwrite",
        "--config-dir",
        cfg_arg.as_str(),
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 2, "stderr: {stderr}");
    Ok(())
}

// ---------------------------------------------------------------------
// Security verbs
// ---------------------------------------------------------------------

#[test]
fn security_verbs_encrypt_inspect_and_decrypt_with_json_contracts() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let input_bytes = std::fs::read(&input)?;
    let out = tempfile::tempdir()?;
    let out_arg = out.path().display().to_string();

    // Per-verb help documents the domain flags.
    let (code, stdout, _) = run(&argv(&["encrypt", "--help"]));
    assert_eq!(code, 0);
    assert!(stdout.contains("--user-password"), "help: {stdout}");
    assert!(stdout.contains("--deny-<PERM>"), "help: {stdout}");

    // Text mode encryption with restrictions.
    let (code, stdout, stderr) = run(&argv(&[
        "encrypt",
        input_arg.as_str(),
        "--user-password",
        "contract-open",
        "--owner-password",
        "contract-owner",
        "--deny-copy",
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("Encrypted"), "stdout: {stdout}");
    let protected = out.path().join("rich-encrypt.pdf");
    assert!(protected.is_file());
    assert_eq!(std::fs::read(&input)?, input_bytes, "input untouched");
    let protected_arg = protected.display().to_string();

    // JSON permission inspection validates against the result schema.
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "permissions",
        protected_arg.as_str(),
        "--password",
        "contract-open",
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    let envelope_schema = load_json(&schema_path("envelope.json"))?;
    validate_against_schema(&envelope_schema, &envelope)?;
    let security_schema = load_json(&schema_path("security-result.json"))?;
    validate_against_schema(&security_schema, &envelope["result"])?;
    assert_eq!(envelope["result"]["operation"], "inspect");
    assert_eq!(envelope["result"]["permissions"]["copy"], false);
    assert_eq!(envelope["result"]["permissions"]["print"], true);
    assert!(envelope["result"]["output"].is_null());

    // JSON decrypt produces a password-free output.
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "decrypt",
        protected_arg.as_str(),
        "--password",
        "contract-open",
        "--out-dir",
        out_arg.as_str(),
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    validate_against_schema(&security_schema, &envelope["result"])?;
    assert_eq!(envelope["result"]["output_encryption"]["encrypted"], false);
    let decrypted = envelope["result"]["output"]
        .as_str()
        .map(PathBuf::from)
        .ok_or("missing output")?;
    assert!(decrypted.is_file());

    // Missing password on the protected input: exit 4, nothing leaked.
    let (code, _stdout, stderr) = run(&argv(&["permissions", protected_arg.as_str()]));
    assert_eq!(code, 4, "stderr: {stderr}");
    for secret in ["contract-open", "contract-owner"] {
        assert!(!stderr.contains(secret), "password leaked: {stderr}");
    }
    Ok(())
}

// ---------------------------------------------------------------------
// convert verb: formats, schema, exit codes and output safety
// ---------------------------------------------------------------------

#[test]
fn convert_all_targets_write_outputs_and_match_the_result_schema() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_text = input.to_string_lossy();
    let schema = load_json(&schema_path("convert-result.json"))?;
    for (target, extension) in [
        ("docx", "docx"),
        ("xlsx", "xlsx"),
        ("pptx", "pptx"),
        ("html", "html"),
        ("rtf", "rtf"),
        ("txt", "txt"),
        ("png", "png"),
        ("jpg", "jpg"),
        ("tiff", "tiff"),
        ("pdfa", "pdf"),
    ] {
        let output = dir.path().join(format!("out-{target}.{extension}"));
        let output_text = output.to_string_lossy();
        let (code, stdout, stderr) = run(&argv(&[
            "--json",
            "convert",
            target,
            input_text.as_ref(),
            "--out",
            output_text.as_ref(),
        ]));
        assert_eq!(code, 0, "{target} stderr: {stderr}");
        assert!(stderr.is_empty(), "{target} printed to stderr: {stderr}");
        let envelope = parse_envelope(&stdout)?;
        validate_against_schema(&schema, &envelope["result"])?;
        assert_eq!(envelope["result"]["format"], target);
        let produced = envelope["outputs"]
            .as_array()
            .ok_or("convert outputs array")?;
        assert!(!produced.is_empty(), "{target} reported no outputs");
        for path in produced {
            let path = path.as_str().ok_or("output path")?;
            let bytes = std::fs::read(path)?;
            assert!(!bytes.is_empty(), "{target} wrote an empty file: {path}");
        }
    }
    Ok(())
}

#[test]
fn convert_safety_flags_and_page_ranges_behave_like_other_verbs() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_text = input.to_string_lossy();
    let planned = dir.path().join("planned.txt");
    let planned_text = planned.to_string_lossy();
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "convert",
        "txt",
        input_text.as_ref(),
        "--out",
        planned_text.as_ref(),
        "--dry-run",
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert!(!planned.exists(), "dry run wrote a file");
    assert_eq!(envelope["result"]["pages"], 0);

    std::fs::write(&planned, b"keep me\n")?;
    let (code, _, _) = run(&argv(&[
        "convert",
        "txt",
        input_text.as_ref(),
        "--out",
        planned_text.as_ref(),
    ]));
    assert_eq!(code, 6, "an existing output must collide");
    assert_eq!(std::fs::read(&planned)?, b"keep me\n");
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "convert",
        "txt",
        input_text.as_ref(),
        "--out",
        planned_text.as_ref(),
        "--overwrite",
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert!(envelope["result"]["pages"].as_u64().unwrap_or(0) > 0);

    let ranged = dir.path().join("ranged.txt");
    let ranged_text = ranged.to_string_lossy();
    let (code, stdout, stderr) = run(&argv(&[
        "--json",
        "convert",
        "txt",
        input_text.as_ref(),
        "--out",
        ranged_text.as_ref(),
        "--pages",
        "2",
    ]));
    assert_eq!(code, 0, "stderr: {stderr}");
    let envelope = parse_envelope(&stdout)?;
    assert_eq!(envelope["result"]["pages"], 1);
    let text = std::fs::read_to_string(&ranged)?;
    assert!(text.contains("Second"), "subset text: {text}");
    assert!(!text.contains("First"), "subset text: {text}");
    Ok(())
}

#[test]
fn convert_usage_errors_have_exit_code_two_and_no_output() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_text = input.to_string_lossy();
    let output = dir.path().join("never.txt");
    let output_text = output.to_string_lossy();
    for args in [
        argv(&["convert"]),
        argv(&["convert", "docx"]),
        argv(&["convert", "unknown", input_text.as_ref()]),
        argv(&["convert", "docx", input_text.as_ref(), "--no-such-flag"]),
        argv(&["convert", "docx", input_text.as_ref(), "--dpi", "0"]),
        argv(&[
            "convert",
            "pdfa",
            input_text.as_ref(),
            "--pdfa-profile",
            "9b",
        ]),
        argv(&[
            "convert",
            "txt",
            input_text.as_ref(),
            input_text.as_ref(),
            "--out",
            output_text.as_ref(),
        ]),
    ] {
        let (code, stdout, _stderr) = run(&args);
        assert_eq!(code, 2, "unexpected success for {args:?}: {stdout}");
    }
    assert!(!output.exists(), "a usage error must not write output");
    Ok(())
}

#[test]
fn convert_pdfa_profiles_carry_trailer_id_and_a1b_uses_classic_xref() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_text = input.to_string_lossy();
    for (profile, header) in [
        ("2b", &b"%PDF-1.7"[..]),
        ("1b", &b"%PDF-1.4"[..]),
        ("3b", &b"%PDF-1.7"[..]),
    ] {
        let output = dir.path().join(format!("archive-{profile}.pdf"));
        let output_text = output.to_string_lossy();
        let (code, _stdout, stderr) = run(&argv(&[
            "--json",
            "convert",
            "pdfa",
            input_text.as_ref(),
            "--pdfa-profile",
            profile,
            "--out",
            output_text.as_ref(),
        ]));
        assert_eq!(code, 0, "{profile} stderr: {stderr}");
        let bytes = std::fs::read(&output)?;
        assert!(bytes.starts_with(header), "{profile} has the wrong header");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/ID"), "{profile} is missing the trailer /ID");
        if profile == "1b" {
            assert!(
                !text.contains("/XRef"),
                "PDF/A-1b must not use xref streams"
            );
        }
    }
    Ok(())
}

#[test]
fn convert_output_equal_to_input_is_a_usage_error_not_a_collision() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_rich_fixture(dir.path())?;
    let input_text = input.to_string_lossy();
    let before = std::fs::read(&input)?;
    // Without --overwrite the input already exists, so a naive collision
    // check would return exit 6. The documented guard must win with exit 2.
    let (code, stdout, _stderr) = run(&argv(&[
        "convert",
        "txt",
        input_text.as_ref(),
        "--out",
        input_text.as_ref(),
    ]));
    assert_eq!(code, 2, "output=input must be a usage error: {stdout}");
    assert_eq!(std::fs::read(&input)?, before, "the input was modified");
    let (code, stdout, _stderr) = run(&argv(&[
        "convert",
        "txt",
        input_text.as_ref(),
        "--out",
        input_text.as_ref(),
        "--overwrite",
    ]));
    assert_eq!(
        code, 2,
        "output=input stays a usage error with --overwrite: {stdout}"
    );
    assert_eq!(std::fs::read(&input)?, before, "the input was modified");
    Ok(())
}
