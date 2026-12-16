#!/usr/bin/env python3
"""Run the quick verification toolchain and print an aggregated summary.

Usage (from the repository root):

    python tools/verify/verify_all.py --out <DIR> [--mpdfu target/debug/mpdfu] \
        [--fast] [--envelope]

``--fast`` skips nested cargo test invocations (the main CI test job already
covers them). Each child script also writes its own ``<name>.json`` report into
the output directory. A child FAIL makes this wrapper exit non-zero; PENDING
items are printed verbatim and counted but never treated as passes.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys

from verify_common import FAIL, PASS, PENDING, REPO_ROOT, Report, default_cli_path, relative

SUMMARY_RE = re.compile(r"(\d+) pass, (\d+) fail, (\d+) pending")


def run_child(
    report: Report,
    name: str,
    argv: list[str],
    out: pathlib.Path,
    timeout: float,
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
            summary = tuple(int(value) for value in found.groups())
            break
    if proc.returncode == 0 and summary and summary[1] == 0:
        report.ok(
            name,
            f"{summary[0]} pass, {summary[1]} fail, {summary[2]} pending",
            report=relative(out / f"{name}.json"),
        )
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
    common = ["--report-json", str(out / "placeholder.json")]
    report = Report("verify-all")

    def child(name: str, parts: list[str], timeout: float = 600.0) -> None:
        parts = [*parts]
        if "--report-json" in parts:
            index = parts.index("--report-json")
            parts[index + 1] = str(out / f"{name}.json")
        run_child(report, name, [python, *parts], out, timeout)

    corpus = out / "fixtures"
    child("fixtures-build", [script("fixtures.py"), "build", "--out", str(corpus)])
    child("fixtures-determinism", [script("fixtures.py"), "check", "--out", str(corpus)])
    child("offline-audit", [script("offline_audit.py"), *common])
    child("contract-suite", [script("contract_suite.py"), "--mpdfu", args.mpdfu, *common])
    security = [script("security_suite.py"), "--mpdfu", args.mpdfu, *common]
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
        *common,
    ]
    if args.envelope:
        benchmark.append("--envelope")
    child("benchmark-quick", benchmark)
    accessibility = [script("accessibility.py"), *common]
    if args.fast:
        accessibility.append("--skip-cargo")
    child("accessibility", accessibility)
    child(
        "sbom-audit",
        [script("sbom_audit.py"), "--out", str(out / "sbom"), "--self-test", *common],
    )
    child("docs-links", [script("docs_links.py"), *common])

    print(f"\nChild reports: {relative(out)}")
    return report.finish(str(out / "verify-all-summary.json"))


if __name__ == "__main__":
    raise SystemExit(main())
