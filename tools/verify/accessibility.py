#!/usr/bin/env python3
"""Accessibility check orchestrator (automated checks + manual templates).

Usage (from the repository root):

    python tools/verify/accessibility.py [--skip-cargo] [--report-json <FILE>]

Automated
  * GUI string-bundle lint (``tools/check_gui_strings.py``): no hardcoded
    user-visible strings outside ``src/i18n/en.json``;
  * i18n bundle structural check: JSON parses and every value is non-empty;
  * GUI crate tests (Rust theme/contrast and resource-bundle completeness)
    via ``cargo test --locked --offline -p mpdfu-gui``.

Manual (reported PENDING with a template path, never claimed as automated)
  * keyboard-only walkthrough;
  * screen-reader pass with the OS accessibility API;
  * high-contrast / theme review on each platform.

No GUI product code is edited by this harness.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import subprocess
from typing import Any

from verify_common import REPO_ROOT, Report, relative

TEMPLATE = REPO_ROOT / "tools" / "verify" / "templates" / "manual-accessibility-audit.md"
AUDIT = REPO_ROOT / "tools" / "verify" / "accessibility-audit-2026-12-18.md"
BUNDLE = REPO_ROOT / "crates" / "mpdfu-gui" / "src" / "i18n" / "en.json"


def run_script(report: Report, skip_cargo: bool, cargo_timeout: float) -> None:
    lint = REPO_ROOT / "tools" / "check_gui_strings.py"
    try:
        proc = subprocess.run(
            ["python", str(lint), "--root", "crates/mpdfu-gui/src"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            timeout=120,
            check=False,
        )
        tail = proc.stdout.decode("utf-8", "replace").strip().splitlines()[-3:]
        report.check(
            "a11y/string-bundle-lint",
            proc.returncode == 0,
            " | ".join(tail) if tail else f"exit {proc.returncode}",
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        report.fail("a11y/string-bundle-lint", str(exc))

    if skip_cargo:
        report.pending("a11y/gui-theme-tests", "cargo tests skipped (--skip-cargo)")
    else:
        try:
            proc = subprocess.run(
                ["cargo", "test", "--locked", "--offline", "-p", "mpdfu-gui"],
                cwd=str(REPO_ROOT),
                capture_output=True,
                timeout=cargo_timeout,
                check=False,
            )
            tail = proc.stderr.decode("utf-8", "replace").strip().splitlines()[-4:]
            report.check(
                "a11y/gui-theme-tests",
                proc.returncode == 0,
                f"exit {proc.returncode}; {' | '.join(tail)}",
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            report.fail("a11y/gui-theme-tests", str(exc))


def bundle_check(report: Report) -> None:
    if not BUNDLE.is_file():
        report.fail("a11y/bundle-structure", f"missing {relative(BUNDLE)}")
        return
    try:
        data: Any = json.loads(BUNDLE.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        report.fail("a11y/bundle-structure", str(exc))
        return
    values: list[str] = []

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            for child in node.values():
                walk(child)
        elif isinstance(node, str):
            values.append(node)

    walk(data)
    empty = [value for value in values if not value.strip()]
    report.check(
        "a11y/bundle-structure",
        bool(values) and not empty,
        f"{len(values)} bundle strings, {len(empty)} empty",
    )


def manual_items(report: Report) -> None:
    if TEMPLATE.is_file():
        report.ok("a11y/manual-template", f"available at {relative(TEMPLATE)}")
    else:
        report.fail("a11y/manual-template", f"missing {relative(TEMPLATE)}")
    if AUDIT.is_file():
        report.ok(
            "a11y/audit-report",
            f"archived screen inventory and findings at {relative(AUDIT)}",
        )
    else:
        report.fail("a11y/audit-report", f"missing {relative(AUDIT)}")
    for name, reason in (
        ("keyboard-walkthrough", "requires a human at a physical keyboard"),
        ("screen-reader", "requires an OS screen reader and a human listener"),
        ("high-contrast-theme", "requires platform theme switching and visual review"),
    ):
        report.pending(
            f"a11y/manual/{name}",
            f"{reason}; record results in {relative(TEMPLATE)}; "
            f"current status in {relative(AUDIT)}",
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-cargo", action="store_true", help="skip the GUI crate tests")
    parser.add_argument("--cargo-timeout", type=float, default=600.0)
    parser.add_argument("--report-json", default=None)
    args = parser.parse_args(argv)

    report = Report("accessibility checks")
    run_script(report, args.skip_cargo, args.cargo_timeout)
    bundle_check(report)
    manual_items(report)
    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
