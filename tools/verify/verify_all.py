#!/usr/bin/env python3
"""Run the quick verification toolchain and print an aggregated summary.

Usage (from the repository root):

    python tools/verify/verify_all.py --out <DIR> [--mpdfu target/debug/mpdfu] \
        [--fast] [--envelope]

``--fast`` skips the redundant full cargo-test invocations inside the security
and accessibility harnesses (the main CI test job already covers them); the
equivalence suite still runs because it executes only named tests, and the
security suite still performs real fuzz, redact and sign/verify/clear CLI runs.
Every child writes its own ``<name>.json`` report and the wrapper verifies the
file exists before citing it. A child FAIL makes this wrapper exit non-zero;
PENDING and ADVISORY items are printed verbatim and never treated as release
passes.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys

from verify_common import FAIL, PASS, PENDING, REPO_ROOT, Report, default_cli_path, relative

SUMMARY_RE = re.compile(r"(\d+) pass, (\d+) fail, (\d+) pending(?:, (\d+) advisory)?")


def run_child(
    report: Report,
    name: str,
    argv: list[str],
    out: pathlib.Path,
    timeout: float,
    report_path: pathlib.Path | None = None,
) -> None:
    print(f"\n===== {name}: {' '.join(argv)} =====")
    try:
        proc = subprocess.run(
            argv,
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        report.fail(name, str(exc))
        return
    text = proc.stdout + ("\n" + proc.stderr if proc.stderr else "")
    lines = text.strip().splitlines()
    print("\n".join(lines[-12:]))
    if len(lines) > 12:
        print(f"... ({len(lines) - 12} earlier lines omitted)")
    summary = None
    for line in reversed(lines):
        found = SUMMARY_RE.search(line)
        if found:
            summary = tuple(int(value) if value else 0 for value in found.groups())
            break
    if proc.returncode == 0 and summary and summary[1] == 0:
        detail = f"{summary[0]} pass, {summary[1]} fail, {summary[2]} pending"
        if summary[3]:
            detail += f", {summary[3]} advisory (not release gates)"
        if report_path is not None:
            if not report_path.is_file():
                report.fail(name, f"child report not written: {relative(report_path)}")
                return
            detail += f"; report={relative(report_path)}"
        report.ok(name, detail, report=relative(report_path) if report_path else "")
    else:
        report.fail(
            name,
            f"exit {proc.returncode}"
            + (f", summary {summary}" if summary else "")
            + (f": {lines[-1] if lines else ''}"),
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for child reports")
    parser.add_argument("--mpdfu", default=default_cli_path())
    parser.add_argument("--fast", action="store_true", help="skip nested cargo test runs")
    parser.add_argument("--envelope", action="store_true")
    args = parser.parse_args(argv)

    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    python = sys.executable
    script = lambda name: str(REPO_ROOT / "tools" / "verify" / name)
    report = Report("verify-all")

    def child(name: str, parts: list[str], timeout: float = 600.0) -> None:
        # Every child supports --report-json; verify the file was actually
        # written so the summary never advertises a report that does not exist.
        report_path = out / f"{name}.json"
        parts = [*parts, "--report-json", str(report_path)]
        run_child(report, name, [python, *parts], out, timeout, report_path)

    corpus = out / "fixtures"
    child("fixtures-build", [script("fixtures.py"), "build", "--out", str(corpus)])
    child("fixtures-determinism", [script("fixtures.py"), "check", "--out", str(corpus)])
    child("offline-audit", [script("offline_audit.py"), "--self-test"])
    child("contract-suite", [script("contract_suite.py"), "--mpdfu", args.mpdfu])
    child("equivalence-suite", [script("equivalence_suite.py")])
    security = [script("security_suite.py"), "--mpdfu", args.mpdfu]
    if args.fast:
        security.append("--skip-cargo")
    child("security-suite", security)
    benchmark = [
        script("benchmark.py"),
        "--out",
        str(out / "benchmark"),
        "--mpdfu",
        args.mpdfu,
        "--mode",
        "quick",
    ]
    if args.envelope:
        benchmark.append("--envelope")
    child("benchmark-quick", benchmark)
    accessibility = [script("accessibility.py")]
    if args.fast:
        accessibility.append("--skip-cargo")
    child("accessibility", accessibility)
    child(
        "sbom-audit",
        [script("sbom_audit.py"), "--out", str(out / "sbom"), "--self-test"],
    )
    child("docs-links", [script("docs_links.py")])
    child(
        "convert-fidelity",
        [
            script("convert/fidelity.py"),
            "--out", str(out / "convert"),
            "--mpdfu", args.mpdfu,
            "--quick",
            "--ocr",
        ],
        timeout=300.0,
    )

    print(f"\nChild reports: {relative(out)}")
    return report.finish(str(out / "verify-all-summary.json"))


if __name__ == "__main__":
    raise SystemExit(main())
