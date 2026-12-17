#!/usr/bin/env python3
"""Black-box CLI contract suite against the built ``mpdfu`` binary.

Usage (from the repository root, after ``cargo build --workspace``):

    python tools/verify/contract_suite.py [--mpdfu target/debug/mpdfu] \
        [--report-json <FILE>]

Checks
  * grammar/help snapshot: counts and verb names are derived from the committed
    grammar and checked against the live binary in both directions; each verb
    has its own help page;
  * JSON envelope and inspect-result schema validation using a dependency-free
    validator over the committed schemas, plus a validator self-test;
  * the exit-code matrix reachable from the real binary (0, 1, 2, 3, 4, 5, 6, 7, 8);
  * password precedence and non-interactive / secret-free behaviour;
  * dry-run, overwrite, collision and deterministic-naming safety;
  * GUI/CLI equivalence is delegated to tools/verify/equivalence_suite.py, which
    runs the in-repo controller-vs-CLI tests.

Codes 7 (batch partial failure) and 8 (cancel) are produced by real batch
jobs below. Code 1 comes from a genuine signature verification, and code 9
(internal) is covered by the Rust dispatch contract test; neither is
fabricated here.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import pathlib
import re
import tempfile
import threading
from typing import Any

from verify_common import (
    FAIL,
    PENDING,
    REPO_ROOT,
    Report,
    add_common_args,
    default_cli_path,
    load_json,
    relative,
    run_cli,
    validate_json_schema,
)
from fixtures import build_pdf

GRAMMAR = REPO_ROOT / "crates" / "mpdfu-cli" / "cli-grammar.json"


def _encrypted_fixture() -> tuple[bytes, str]:
    """Return (encrypted pdf bytes, fixture-only user password)."""
    path = REPO_ROOT / "tools" / "fixtures" / "generate_fixtures.py"
    spec = importlib.util.spec_from_file_location("contract_fixture_gen", path)
    if spec is None or spec.loader is None:  # pragma: no cover - defensive
        raise RuntimeError("cannot load tools/fixtures/generate_fixtures.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    trailer = (
        b" /ID ["
        + module.hex_string(module.FILE_ID)
        + b" "
        + module.hex_string(module.FILE_ID)
        + b"]"
    )
    data = module.assemble(
        module.encrypted_objects(), root_id=8, info_id=1, trailer_extra=trailer + b" /Encrypt 9 0 R"
    )
    return data, module.USER_PASSWORD


def grammar_snapshot(report: Report, binary: str) -> dict[str, Any]:
    """Validate the grammar structurally and against the live binary.

    Counts and specific verb names are deliberately NOT hard-coded: adding a
    verb or a global flag to the committed grammar must pass as long as the
    live help and the implemented flags agree with the grammar.
    """
    grammar = load_json(GRAMMAR)
    verbs = grammar.get("verbs", [])
    flags = grammar.get("global_flags", [])
    codes = [entry.get("code") for entry in grammar.get("exit_codes", [])]
    verb_names = [verb.get("verb") for verb in verbs if isinstance(verb, dict)]
    flag_names = [flag.get("name") for flag in flags if isinstance(flag, dict)]
    errors: list[str] = []
    if not verb_names or len(verb_names) != len(set(verb_names)):
        errors.append("verbs must be a non-empty list of unique names")
    if not flag_names or len(flag_names) != len(set(flag_names)):
        errors.append("global flags must be a non-empty list of unique names")
    # The exit-code vocabulary is a fixed public contract, not an extensible
    # list: it is safe to require 0..9 exactly.
    if codes != list(range(10)):
        errors.append(f"exit codes must be 0..9, got {codes}")
    for verb in verbs:
        missing = {"verb", "about", "usage_args", "domain", "implemented"} - verb.keys()
        if missing:
            errors.append(f"verb {verb.get('verb')!r} missing keys {sorted(missing)}")
    for flag in flags:
        missing = {"name", "description", "takes_value", "value_name"} - flag.keys()
        if missing:
            errors.append(f"flag {flag.get('name')!r} missing keys {sorted(missing)}")
    report.check(
        "grammar-snapshot/structure",
        not errors,
        f"{len(verbs)} verbs, {len(flags)} global flags, exit codes={codes}"
        + (f"; errors={errors}" if errors else ""),
        implemented=[verb["verb"] for verb in verbs if verb.get("implemented")],
    )

    # Derive implemented status from the grammar, then verify it against the
    # live binary. No assumption that a particular verb is or is not present.
    implemented_flags = {
        verb["verb"]: bool(verb.get("implemented"))
        for verb in verbs
        if isinstance(verb.get("verb"), str)
    }
    mismatches: list[str] = []
    for name, declared in implemented_flags.items():
        result = run_cli(binary, ["--json", name], timeout=20)
        message = ""
        if result.stdout.strip().startswith("{"):
            envelope = json.loads(result.stdout)
            errs = envelope.get("errors", [])
            if errs:
                message = str(errs[0].get("message", ""))
        claims_stub = "not implemented yet" in message.lower()
        if claims_stub == declared or result.code != 2:
            mismatches.append(
                f"{name}: declared implemented={declared}, binary says stub={claims_stub}, exit={result.code}"
            )
    report.check(
        "grammar-snapshot/implemented-flags",
        not mismatches,
        f"{len(implemented_flags)} verbs probed"
        + (f"; mismatches={mismatches}" if mismatches else ""),
        mismatches=mismatches,
    )
    return grammar


def help_snapshot(report: Report, binary: str, grammar: dict[str, Any]) -> None:
    """Compare the live root help with the grammar in both directions."""
    result = run_cli(binary, ["--help"], timeout=20)
    text = result.stdout
    grammar_verbs = {
        verb["verb"] for verb in grammar.get("verbs", []) if isinstance(verb.get("verb"), str)
    }
    grammar_flags = {
        flag["name"] for flag in grammar.get("global_flags", []) if isinstance(flag.get("name"), str)
    }
    help_verbs = set(re.findall(r"^  ([a-z][a-z0-9-]*)\s{2,}", text, re.MULTILINE))
    help_flags = set(
        re.findall(r"^  (?:-[A-Za-z], )?(--[a-zA-Z0-9-]+)", text, re.MULTILINE)
    )
    codes = [entry.get("code") for entry in grammar.get("exit_codes", [])]
    missing_codes = [str(code) for code in codes if f"  {code} " not in text]
    problems: list[str] = []
    for label, expected, actual in (
        ("verbs", grammar_verbs, help_verbs),
        ("flags", grammar_flags, help_flags),
    ):
        missing = sorted(expected - actual)
        extra = sorted(actual - expected)
        if missing or extra:
            problems.append(f"{label}: missing={missing} extra={extra}")
    if missing_codes:
        problems.append(f"exit codes missing: {missing_codes}")
    report.check(
        "help-snapshot/root",
        result.code == 0 and not problems,
        f"exit {result.code}; {len(grammar_verbs)} verbs, {len(grammar_flags)} flags"
        + (f"; problems={problems}" if problems else ""),
    )
    bad: list[str] = []
    for verb in sorted(grammar_verbs):
        page = run_cli(binary, [verb, "--help"], timeout=20)
        if page.code != 0 or f"mpdfu {verb} -" not in page.stdout:
            bad.append(f"{verb}(exit {page.code})")
    report.check(
        "help-snapshot/per-verb",
        not bad,
        f"{len(grammar_verbs)} verb help pages checked" + (f"; bad={bad}" if bad else ""),
    )


def schema_checks(report: Report, binary: str, pdf: pathlib.Path) -> None:
    envelope_schema = load_json(REPO_ROOT / "crates" / "mpdfu-cli" / "schemas" / "envelope.json")
    inspect_schema = load_json(
        REPO_ROOT / "crates" / "mpdfu-cli" / "schemas" / "inspect-result.json"
    )
    result = run_cli(binary, ["--json", "inspect", str(pdf)], timeout=20)
    valid = False
    if result.code == 0 and result.stdout.strip().startswith("{"):
        envelope = json.loads(result.stdout)
        env_errors = validate_json_schema(envelope_schema, envelope)
        result_errors = validate_json_schema(inspect_schema, envelope.get("result"))
        valid = not env_errors and not result_errors
        detail = f"envelope errors={env_errors[:3]}; result errors={result_errors[:3]}"
    else:
        detail = f"inspect --json exit {result.code}: {result.stderr[:120]}"
    report.check("json-schema/inspect", valid, detail)

    # Validator self-test: a mutated envelope must be rejected.
    if valid:
        mutated = json.loads(result.stdout)
        mutated.pop("ok", None)
        rejected = bool(validate_json_schema(envelope_schema, mutated))
        report.check("json-schema/validator-self-test", rejected, "mutated envelope rejected")
    else:
        report.fail("json-schema/validator-self-test", "skipped: no valid envelope to mutate")

    # Every committed result schema is structurally loadable and referenced.
    schemas = sorted((REPO_ROOT / "crates" / "mpdfu-cli" / "schemas").glob("*.json"))
    grammar = load_json(GRAMMAR)
    referenced = {
        pathlib.Path(value).name
        for value in (
            grammar.get("envelope_schema"),
            grammar.get("inspect_result_schema"),
        )
        if value
    }
    report.check(
        "json-schema/inventory",
        bool(schemas) and referenced.issubset({path.name for path in schemas}),
        f"{len(schemas)} schemas: {', '.join(path.name for path in schemas)}",
    )


def exit_code_matrix(
    report: Report,
    binary: str,
    pdf: pathlib.Path,
    encrypted: pathlib.Path,
    user_password: str,
    work: pathlib.Path,
) -> None:
    cases: list[tuple[str, list[str], int]] = [
        ("0 success", ["inspect", str(pdf)], 0),
        ("2 usage", ["--json", "inspect"], 2),
        ("3 missing input", ["inspect", str(work / "absent.pdf")], 3),
        ("4 password", ["inspect", str(encrypted)], 4),
        ("5 unsupported input", ["inspect", str(work / "garbage.bin")], 5),
    ]
    for name, args, expected in cases:
        result = run_cli(binary, args, timeout=20)
        report.check(
            f"exit-code/{name}",
            result.code == expected,
            f"expected {expected}, got {result.code}",
        )
    # Code 6 through a real collision (deterministic 3-digit part name).
    stem = "collide"
    existing = work / "collide-extract-001.pdf"
    existing.write_bytes(b"pre-existing output")
    result = run_cli(binary, ["extract", str(pdf), "--pages", "1", "--out", stem], timeout=20)
    report.check(
        "exit-code/6 output collision",
        result.code == 6 and existing.read_bytes() == b"pre-existing output",
        f"exit {result.code}; existing file unchanged={existing.read_bytes() == b'pre-existing output'}",
    )
    # Code 1 through a real, completed negative verification: a genuine
    # signature made with a generated certificate is valid but untrusted
    # without an explicit local trust anchor.
    signed = work / "contract-signed.pdf"
    keys = work / "contract-keys"
    keys.mkdir()
    sign = run_cli(
        binary,
        [
            "sign", str(pdf), "--generate-self-signed", "--subject-cn", "Contract Signer",
            "--key-algorithm", "ecdsa-p256", "--keystore", str(keys),
            "--keystore-passphrase", "contract-signing-passphrase", "--invisible",
            "--out", str(signed),
        ],
        timeout=60,
    )
    if sign.code == 0 and signed.is_file():
        negative = run_cli(binary, ["verify", str(signed)], timeout=30)
        report.check(
            "exit-code/1 verification-negative",
            negative.code == 1,
            f"expected 1, got {negative.code}",
        )
    else:
        report.fail(
            "exit-code/1 verification-negative",
            f"could not create a real signature (exit {sign.code})",
        )
    # Code 7: a real batch with one missing input among successful items.
    batch_out = work / "contract-batch-out"
    batch_args = [
        "batch", "--operation", "rotate",
        "--input", str(pdf),
        "--input", str(work / "absent-batch-input.pdf"),
        "--arg", "--angle", "--arg", "90", "--arg", "{input}",
        "--out-dir", str(batch_out), "--json",
    ]
    partial = run_cli(binary, batch_args, timeout=60)
    report.check(
        "exit-code/7 batch partial failure",
        partial.code == 7 and '"status": "failed"' in partial.stdout,
        f"expected 7 and a failed item, got {partial.code}",
    )

    # Code 8: a real cancellation through a file watched by the runner.
    cancel_file = work / "contract-batch-cancel"
    list_file = work / "contract-batch-inputs.txt"
    list_file.write_text("\n".join([str(pdf)] * 25) + "\n", encoding="utf-8")
    cancel_args = [
        "batch", "--operation", "rotate", "--input-list", str(list_file),
        "--arg", "--angle", "--arg", "90", "--arg", "{input}",
        "--out-dir", str(work / "contract-batch-cancel-out"),
        "--cancel-file", str(cancel_file), "--json",
    ]
    timer = threading.Timer(0.3, lambda: cancel_file.write_bytes(b"stop"))
    timer.start()
    cancelled = run_cli(binary, cancel_args, timeout=90)
    timer.join()
    report.check(
        "exit-code/8 batch cancelled",
        cancelled.code == 8 and '"cancelled": true' in cancelled.stdout,
        f"expected 8 and a cancelled report, got {cancelled.code}",
    )
    report.pending(
        "exit-code/9",
        "internal errors are covered by the Rust dispatch contract test; not reachable intentionally",
    )


def password_checks(
    report: Report, binary: str, encrypted: pathlib.Path, user_password: str
) -> None:
    path = str(encrypted)
    flag = run_cli(binary, ["inspect", path, "--password", user_password], timeout=20)
    report.check(
        "password/flag opens",
        flag.code == 0 and user_password not in flag.stdout + flag.stderr,
        f"exit {flag.code}; secret absent={user_password not in flag.stdout + flag.stderr}",
    )
    via_env = run_cli(
        binary, ["inspect", path], timeout=20, env={"MPDFU_PASSWORD": user_password}
    )
    report.check("password/environment opens", via_env.code == 0, f"exit {via_env.code}")
    wrong_flag = run_cli(
        binary,
        ["inspect", path, "--password", "wrong-fixture-password"],
        timeout=20,
        env={"MPDFU_PASSWORD": user_password},
    )
    report.check(
        "password/flag beats environment",
        wrong_flag.code == 4,
        f"wrong flag with correct env -> exit {wrong_flag.code}",
    )
    via_stdin = run_cli(
        binary,
        ["inspect", path, "--password-stdin"],
        timeout=20,
        stdin_data=(user_password + "\n").encode(),
    )
    report.check("password/stdin opens", via_stdin.code == 0, f"exit {via_stdin.code}")
    closed = run_cli(binary, ["inspect", path], timeout=20)
    report.check(
        "password/non-interactive",
        closed.code == 4
        and "Password:" not in closed.stderr
        and user_password not in closed.stdout + closed.stderr,
        f"exit {closed.code}; no prompt/secret leaked",
    )


def safety_checks(report: Report, binary: str, pdf: pathlib.Path, work: pathlib.Path) -> None:
    fresh = run_cli(
        binary,
        [
            "--json",
            "extract",
            str(pdf),
            "--pages",
            "1",
            "--out",
            "planned",
            "--dry-run",
            "--deterministic",
        ],
        timeout=20,
    )
    planned_written = False
    planned_name = ""
    if fresh.code == 0 and fresh.stdout.strip().startswith("{"):
        envelope = json.loads(fresh.stdout)
        outputs = envelope.get("outputs", [])
        planned_name = outputs[0] if outputs else ""
        planned_written = bool(planned_name) and pathlib.Path(planned_name).exists()
    report.check(
        "safety/dry-run",
        fresh.code == 0 and not planned_written,
        f"exit {fresh.code}; planned={planned_name!r}; file created={planned_written}",
    )
    report.check(
        "safety/deterministic-name",
        planned_name.endswith("planned-extract-001.pdf"),
        f"planned output: {planned_name}",
    )
    # --yes never bypasses a collision.
    collision = work / "yes-extract-001.pdf"
    collision.write_bytes(b"keep")
    yes = run_cli(
        binary,
        ["extract", str(pdf), "--pages", "1", "--out", "yes", "--yes"],
        timeout=20,
    )
    report.check(
        "safety/yes-does-not-overwrite",
        yes.code == 6 and collision.read_bytes() == b"keep",
        f"exit {yes.code}; unchanged={collision.read_bytes() == b'keep'}",
    )
    overwrite = run_cli(
        binary,
        ["extract", str(pdf), "--pages", "1", "--out", "yes", "--overwrite"],
        timeout=20,
    )
    report.check(
        "safety/overwrite",
        overwrite.code == 0 and collision.read_bytes() != b"keep",
        f"exit {overwrite.code}; replaced={collision.read_bytes() != b'keep'}",
    )
    report.pending(
        "gui-cli-equivalence/os-automation",
        "full OS-level GUI automation comparison is out of scope; controller/model "
        "equivalence with byte-level output checks runs in equivalence_suite.py",
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    add_common_args(parser)
    args = parser.parse_args(argv)
    binary = args.mpdfu
    report = Report("contract suite")
    if not pathlib.Path(binary).is_file():
        report.fail("binary", f"not found: {binary} (run cargo build --workspace first)")
        return report.finish(args.report_json)

    grammar = grammar_snapshot(report, binary)
    help_snapshot(report, binary, grammar)

    with tempfile.TemporaryDirectory(prefix="verify-contract-") as temp:
        work = pathlib.Path(temp)
        pdf = work / "contract.pdf"
        pdf.write_bytes(
            build_pdf({"title": "Contract Fixture", "pages": [{"text": "A"}, {"text": "B"}]})
        )
        (work / "garbage.bin").write_bytes(b"not a pdf at all")
        encrypted_bytes, user_password = _encrypted_fixture()
        encrypted = work / "contract-encrypted.pdf"
        encrypted.write_bytes(encrypted_bytes)
        schema_checks(report, binary, pdf)
        exit_code_matrix(report, binary, pdf, encrypted, user_password, work)
        password_checks(report, binary, encrypted, user_password)
        safety_checks(report, binary, pdf, work)

    report.metadata["binary"] = relative(binary)
    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
