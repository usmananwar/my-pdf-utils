#!/usr/bin/env python3
"""Run the in-repo controller/model-vs-CLI equivalence tests.

Usage (from the repository root, after ``cargo build --workspace``):

    python tools/verify/equivalence_suite.py [--report-json <FILE>]

What this checks
  * Discovers the available Rust tests with ``cargo test -- --list``; a required
    equivalence test that is missing is a FAIL, never a silent skip.
  * Runs each discovered controller-vs-CLI test and reports PASS per test.
  * Reports PASS per implemented verb whose controller family is covered by a
    byte-level representative test (see the coverage note below).
  * Reports PENDING for unimplemented verbs and for the explicit coverage gaps
    where no dedicated per-verb equivalence test exists in the repository. The
  security family is covered by the GUI security/encryption test and the real
  sign/verify/clear workspace test; read-only `inspect` and hardware `scan`
  remain explicitly PENDING.

Scope: this is controller/model equivalence plus byte-level output equality,
NOT full OS GUI automation. The GUI forms/screens and the CLI both call the
same domain controller/executor; the Rust tests compare the two paths on a
representative operation. A verb reported PASS here inherits that shared-path
guarantee, and the exact representative test is printed in the detail. Verbs
without a dedicated test are listed as coverage gaps rather than claimed as
fully verified.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
from typing import Any

from verify_common import REPO_ROOT, Report, add_common_args, load_json, relative

GRAMMAR = REPO_ROOT / "crates" / "mpdfu-cli" / "cli-grammar.json"
TEST_LINE = re.compile(r"^(\S+):\s+test$", re.MULTILINE)

# Required tests, discovered dynamically by name but declared here so a
# deletion is a real failure. `representative` is the operation the test
# actually exercises; `family` lists the verbs sharing that controller path.
TEST_SPECS: list[dict[str, Any]] = [
    {
        "name": "cli_and_gui_forms_build_equivalent_tasks",
        "package": "mpdfu-ocr",
        "representative": "ocr",
        "family": "ocr",
        "note": "OCRForm and the CLI flag parser build identical searchable-PDF tasks",
    },
    {
        "name": "gui_controller_and_cli_produce_equivalent_documents",
        "package": "mpdfu-pages",
        "representative": "extract",
        "family": "pages",
        "note": "PagesForm controller vs CLI dispatch, byte-equal PDF output",
    },
    {
        "name": "screen_controller_matches_cli_dispatch",
        "package": "mpdfu-gui",
        "representative": "extract",
        "family": "pages",
        "note": "GUI screen run_blocking vs CLI dispatch, byte-equal PDF output",
    },
    {
        "name": "gui_controller_and_cli_produce_identical_outputs",
        "package": "mpdfu-forms",
        "representative": "form",
        "family": "forms",
        "note": "FormsForm controller vs CLI fill, byte-equal output and field values",
    },
    {
        "name": "gui_form_and_cli_dispatch_produce_equivalent_documents",
        "package": "mpdfu-editing",
        "representative": "watermark",
        "family": "insert",
        "note": "InsertForm job vs CLI dispatch, byte-equal output and inspect result",
    },
    {
        "name": "compress_preview_and_job_agree_with_the_written_output",
        "package": "mpdfu-gui",
        "representative": "compress",
        "family": "compress",
        "note": "GUI CompressForm preview and job vs written output; exact size, page count",
    },
    {
        "name": "redact_confirmation_removes_sentinel_and_paints_black",
        "package": "mpdfu-gui",
        "representative": "redact",
        "family": "redact",
        "note": "GUI RedactForm confirmation/job vs engine removal and opaque render",
    },
    {
        "name": "deep_scan_finds_zero_targeted_sentinels_in_every_structure",
        "package": "mpdfu-editing",
        "representative": "redact",
        "family": "redact",
        "note": "Parser deep scan: targeted sentinel absent, outside-rect text searchable",
    },
    {
        "name": "absolute_rect_and_all_rotations_land_the_box_without_displacement",
        "package": "mpdfu-editing",
        "representative": "redact",
        "family": "redact",
        "note": "Absolute user-space rectangles with CropBox origin and all four rotations",
    },
    {
        "name": "gui_image_form_and_cli_args_build_equivalent_tasks",
        "package": "mpdfu-gui",
        "representative": "image2pdf",
        "family": "conversion",
        "note": "GUI Image2PdfForm and CLI flags build identical tasks and byte-equal deterministic PDFs",
    },
    {
        "name": "convert_form_and_cli_args_build_equivalent_tasks",
        "package": "mpdfu-gui",
        "representative": "convert",
        "family": "conversion",
        "note": "GUI ConvertForm and CLI flags build identical tasks with OCR off and on (OCR flags emitted only when enabled)",
    },
    {
        "name": "batch_form_and_cli_are_equivalent",
        "package": "mpdfu-gui",
        "representative": "batch",
        "family": "batch",
        "note": "GUI BatchForm and CLI flags build the same spec; equal engine outcomes",
    },
    {
        "name": "cli_and_screen_contexts_agree_on_global_options",
        "package": "mpdfu-gui",
        "representative": "global-options",
        "family": "global-options",
        "note": "GUI screen context agrees with CLI global option mapping",
    },
    {
        "name": "edit_workspace_matches_direct_domain_commands",
        "package": "mpdfu-gui",
        "representative": "edit",
        "family": "edit",
        "note": "GUI Edit workspace commands and direct EditSession commands produce byte-identical saved PDFs",
    },
    {
        "name": "gui_and_cli_paths_produce_equivalent_documents",
        "package": "mpdfu-gui",
        "representative": "encrypt",
        "family": "security",
        "note": "GUI security form and CLI encrypt dispatch agree on permissions and reopen identically",
    },
    {
        "name": "signing_workspace_signs_verifies_and_clears",
        "package": "mpdfu-gui",
        "representative": "sign/verify/clear",
        "family": "security",
        "note": "GUI signing workspace signs a real document, verifies it with a local trust anchor and clears it",
    },
    {
        "name": "non_default_languages_are_equivalent_between_cli_and_gui",
        "package": "mpdfu-ocr",
        "representative": "ocr-languages",
        "family": "ocr",
        "note": "Non-default OCR language options map identically through the CLI parser and GUI form",
    },
]

FAMILY_VERBS: dict[str, set[str]] = {
    "pages": {"merge", "split", "extract", "rotate", "mix"},
    "forms": {"form"},
    "insert": {"watermark", "header-footer", "page-numbers", "insert", "flatten"},
    "compress": {"compress"},
    "redact": {"redact"},
    "batch": {"batch"},
    "conversion": {"image2pdf", "convert"},
    "ocr": {"ocr", "langpack"},
    "security": {"encrypt", "decrypt", "permissions", "sign", "verify", "clear"},
    "global-options": set(),
    # Editing is interactive/GUI-only: no CLI verb claims this family.
    "edit": set(),
}


def discover_tests(report: Report, timeout: float) -> set[str]:
    try:
        proc = subprocess.run(
            ["cargo", "test", "--workspace", "--locked", "--offline", "--", "--list"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        report.fail("equivalence/discovery", str(exc))
        return set()
    text = proc.stdout.decode("utf-8", "replace") + "\n" + proc.stderr.decode("utf-8", "replace")
    names = {match.group(1).strip() for match in TEST_LINE.finditer(text)}
    report.check(
        "equivalence/discovery",
        bool(names),
        f"{len(names)} Rust tests discovered"
        + ("" if proc.returncode == 0 else f"; cargo exit {proc.returncode}"),
    )
    return names


def run_test(
    spec: dict[str, Any], full_name: str, timeout: float
) -> tuple[bool, str]:
    command = [
        "cargo", "test", "--locked", "--offline",
        "-p", str(spec["package"]), str(spec["name"]),
    ]
    try:
        proc = subprocess.run(
            command, cwd=str(REPO_ROOT), capture_output=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return False, str(exc)
    text = proc.stdout.decode("utf-8", "replace") + "\n" + proc.stderr.decode("utf-8", "replace")
    # A zero-test binary also prints "test result: ok", so require an actual
    # passing count and the test's presence in the output.
    passing = [
        int(count)
        for count in re.findall(r"test result: ok\.\s+(\d+) passed", text)
    ]
    ran = full_name.split("::")[-1] in text and any(count >= 1 for count in passing)
    ok = proc.returncode == 0 and ran
    tail = [
        line.strip()
        for line in text.splitlines()
        if re.search(r"test result: ok\.\s+[1-9]\d* passed", line)
        or "test result: FAILED" in line
    ]
    detail = tail[0] if tail else (f"exit {proc.returncode}; no passing test run")
    return ok, detail


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    add_common_args(parser, cli=False)
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args(argv)

    report = Report("equivalence suite")
    discovered = discover_tests(report, args.timeout)
    grammar = load_json(GRAMMAR)
    implemented = {
        verb["verb"]
        for verb in grammar.get("verbs", [])
        if isinstance(verb, dict) and verb.get("implemented")
    }
    report.metadata["implemented_verbs"] = sorted(implemented)

    test_results: dict[str, bool] = {}
    for spec in TEST_SPECS:
        name = str(spec["name"])
        matches = [item for item in discovered if item == name or item.endswith("::" + name)]
        if not matches:
            report.fail(
                f"equivalence/test/{name}",
                f"required equivalence test not found for package {spec['package']}",
            )
            test_results[name] = False
            continue
        ok, detail = run_test(spec, matches[0], args.timeout)
        test_results[name] = ok
        report.add(
            f"equivalence/test/{name}",
            "PASS" if ok else "FAIL",
            f"{spec['note']}; {detail}",
            package=spec["package"],
            representative=spec["representative"],
        )

    family_ok: dict[str, bool] = {}
    for family in FAMILY_VERBS:
        specs = [spec for spec in TEST_SPECS if spec["family"] == family]
        family_ok[family] = all(test_results.get(str(spec["name"]), False) for spec in specs)
        if family_ok[family]:
            report.ok(
                f"equivalence/family/{family}",
                f"{len(specs)} byte-level test(s) pass: "
                + ", ".join(str(spec["name"]) for spec in specs),
            )
        else:
            report.fail(
                f"equivalence/family/{family}",
                "one or more required equivalence tests missing or failing",
            )

    covered: set[str] = set()
    for verb in sorted(implemented):
        family = next(
            (name for name, verbs in FAMILY_VERBS.items() if verb in verbs), None
        )
        if family is None:
            if verb == "inspect":
                report.pending(
                    f"equivalence/{verb}",
                    "read-only verb: no GUI job or controller mutation to compare; "
                    "its JSON result is covered by the contract schema suite",
                )
            else:
                report.pending(
                    f"equivalence/{verb}",
                    "implemented verb has no GUI controller/GUI screen path or no "
                    "dedicated equivalence test in this build",
                )
            continue
        covered.add(verb)
        if family_ok[family]:
            evidence = ", ".join(
                str(spec["name"])
                for spec in TEST_SPECS
                if spec["family"] == family
            )
            representatives = ", ".join(
                str(spec["representative"])
                for spec in TEST_SPECS
                if spec["family"] == family and spec["representative"] != "global-options"
            )
            report.ok(
                f"equivalence/{verb}",
                f"shared {family} controller path; representative byte-level "
                f"test(s) [{evidence}] exercise {representatives or 'option mapping'}; "
                "coverage=representative (not a per-verb GUI test)",
                family=family,
                coverage="representative",
                evidence=evidence.split(", "),
            )
        else:
            report.fail(f"equivalence/{verb}", f"{family} controller tests failed or are missing")

    gaps = sorted(implemented - covered)
    report.pending(
        "equivalence/coverage-gaps",
        "no dedicated controller-vs-CLI equivalence test for: "
        + (", ".join(gaps) if gaps else "none")
        + "; both frontends still share the domain controller, but a per-verb "
        "byte-level test must be added by the owning feature issue",
        verbs=gaps,
    )
    for verb in sorted(
        verb["verb"]
        for verb in grammar.get("verbs", [])
        if isinstance(verb, dict) and not verb.get("implemented")
    ):
        report.pending(
            f"equivalence/{verb}",
            "verb not implemented; the harness discovers it from grammar automatically",
        )

    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
