#!/usr/bin/env python3
"""Performance benchmark harness for the current, measurable CLI operations.

Usage (from the repository root):

    python tools/verify/benchmark.py --out <DIR> [--mpdfu target/debug/mpdfu] \
        [--mode quick|release] [--repetitions 3] [--envelope] \
        [--envelope-pages 2000] [--envelope-mb 0] [--report-json <FILE>]

The report (JSON + Markdown) records OS/CPU/RAM, cache state, corpus details,
repetitions, per-operation statistics (min/median/mean/max/stdev), peak RSS
where a stdlib API is available, and measured-vs-budget results.

Reference-class machine for the published budgets: 4 cores, 16 GB RAM, SSD,
1080p display. CI uses ``--mode quick`` with advisory (relaxed) budgets so
slow hosted runners do not turn a smoke benchmark into a flaky gate; release
benchmarks must run on the documented reference class with ``--mode release``.

Release truth for long/hardware operations is the archived, non-reference
hardening report in ``tools/verify/bench_reports/``. Quick mode cites its
measured numbers as ADVISORY evidence (never a release PASS) and keeps only
display, cold-cache, reference-hardware and human gates PENDING. No smoke
result is promoted into a release budget result.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import math
import os
import pathlib
import platform
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any, Callable

from verify_common import (
    ADVISORY,
    PENDING,
    REPO_ROOT,
    Report,
    add_common_args,
    load_json,
    relative,
)
from fixtures import build_envelope, build_pdf

REFERENCE = {
    "cpu_cores": 4,
    "ram_gb": 16,
    "storage": "SSD",
    "display": "1080p",
}
RELEASE_BUDGETS_S = {
    "cold-version": 1.0,
    "cold-help": 1.0,
    "gui-smoke-exit": 5.0,
    "inspect-typical": 1.0,
    "merge-typical": 3.0,
    "split-typical": 3.0,
    "extract-typical": 3.0,
    "rotate-typical": 3.0,
    "inspect-envelope": 30.0,
}
QUICK_BUDGETS_S = {key: 120.0 for key in RELEASE_BUDGETS_S}

ARCHIVE_REPORT = "tools/verify/bench_reports/hardening-2026-12-18.md"
ARCHIVE_JSON = REPO_ROOT / "tools" / "verify" / "bench_reports" / "hardening-2026-12-18.json"

# Headless measurements already recorded by the full hardening harness. They
# are cited as ADVISORY evidence here; they are not release PASS results and
# the non-reference host is stated explicitly in every line.
ARCHIVED_EVIDENCE: dict[str, tuple[str, ...]] = {
    "benchmark/cancel-acknowledgement": (
        "cancel-acknowledge", "cancel-termination", "cancel-integrity"
    ),
    "benchmark/ui-thread-stall-headless": ("ui-thread-stall",),
    "benchmark/ocr-100-pages": ("E7-ocr-time", "E7-ocr-recall"),
    "benchmark/conversion-2000-pages": (
        "E8-convert-txt-2000p", "E8-convert-html-2000p",
        "E9-convert-docx-2000p", "E9-convert-xlsx-2000p",
        "E10-convert-pdfa-2000p",
    ),
    "benchmark/batch-cadence": ("batch-cadence",),
    "benchmark/session-restore-model": ("session-restore-10-tabs",),
    "benchmark/search-2000-pages-headless": ("E2-search-2000p",),
    "benchmark/envelope-operations": (
        "E1-open-first-page-500mb", "E1-open-first-page-2000p",
        "E3-merge-500mb", "E4-split-every-500mb", "E4-split-size-2000p",
        "E5-extract-200p", "E6-rotate-2000p",
    ),
    "benchmark/memory-headless": ("RSS-2000p-session", "RSS-4000p-open"),
}

# Only genuinely display-bound, cold-cache, reference-hardware or human gates
# stay PENDING; each reason points at the headless evidence that does exist.
MANUAL_PENDING_OPERATIONS = [
    (
        "gui-first-page",
        "Interactive first-page visibility needs a display and 10 real opens; "
        "headless open+first-page sums are archived as non-reference evidence",
    ),
    (
        "ui-thread-stall-display",
        "Display composition during a 500 MB conversion needs an interactive "
        "screen; headless poll/frame stall is archived as non-reference evidence",
    ),
    (
        "session-restore-interactive",
        "Interactive painting of 10 restored tabs needs a display; the headless "
        "model restore is archived as non-reference evidence",
    ),
    (
        "cold-cache-start",
        "A provably cold file-cache window needs a restarted reference-class "
        "host; this host does not drop caches and the cold headless shell start "
        "is archived as non-reference evidence",
    ),
    (
        "memory-2000-4000-pages",
        "Peak RSS via getrusage is unavailable on Windows and a 2,000-page "
        "interactive session cannot be sampled portably; archived peak-working-set "
        "numbers are non-reference evidence and the <=4 GB/no-OOM gate needs a "
        "reference-class run",
    ),
    (
        "reference-class-rerun",
        "All MUST budgets must be re-measured on 4 cores / 16 GB / SSD / 1080p "
        "with dropped caches before v1.0 sign-off; see the archived report",
    ),
]


def load_archive(report: Report) -> dict[str, dict[str, Any]]:
    """Load the committed, machine-readable archival budget evidence."""
    if not ARCHIVE_JSON.is_file():
        report.fail("benchmark/archive", f"missing {relative(ARCHIVE_JSON)}")
        return {}
    try:
        data = load_json(ARCHIVE_JSON)
    except (OSError, ValueError) as exc:
        report.fail("benchmark/archive", f"cannot parse {relative(ARCHIVE_JSON)}: {exc}")
        return {}
    entries = {
        item["id"]: item
        for item in data.get("budgets", [])
        if isinstance(item, dict) and isinstance(item.get("id"), str)
    }
    if not entries:
        report.fail("benchmark/archive", "no budget entries in archived evidence")
        return {}
    report.ok(
        "benchmark/archive",
        f"{len(entries)} measured budget entries from {relative(ARCHIVE_JSON)}; "
        f"narrative in {ARCHIVE_REPORT} (non-reference host)",
    )
    return entries


# ---------------------------------------------------------------------------
# Machine facts and peak RSS
# ---------------------------------------------------------------------------

def ram_gb() -> float | None:
    if hasattr(os, "sysconf") and hasattr(os, "sysconf_names"):
        try:
            pages = os.sysconf("SC_PHYS_PAGES")
            page_size = os.sysconf("SC_PAGE_SIZE")
            return round(pages * page_size / (1024**3), 1)
        except (ValueError, OSError, AttributeError):
            pass
    if os.name == "nt":
        class MemoryStatus(ctypes.Structure):
            _fields_ = [
                ("dwLength", ctypes.c_ulong),
                ("dwMemoryLoad", ctypes.c_ulong),
                ("ullTotalPhys", ctypes.c_ulonglong),
                ("ullAvailPhys", ctypes.c_ulonglong),
                ("ullTotalPageFile", ctypes.c_ulonglong),
                ("ullAvailPageFile", ctypes.c_ulonglong),
                ("ullTotalVirtual", ctypes.c_ulonglong),
                ("ullAvailVirtual", ctypes.c_ulonglong),
                ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
            ]

        status = MemoryStatus()
        status.dwLength = ctypes.sizeof(status)
        try:
            ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status))
            return round(status.ullTotalPhys / (1024**3), 1)
        except (AttributeError, OSError):
            pass
    return None


def machine_info() -> dict[str, Any]:
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "cpu_count": os.cpu_count(),
        "ram_gb": ram_gb(),
        "python": platform.python_version(),
        "reference_class": REFERENCE,
        "cache_state": (
            "sample 1 cold (process start); samples 2..n warm; CPU caches are "
            "not explicitly flushed because no portable stdlib API exists"
        ),
    }


def peak_rss_before() -> int:
    if not sys.platform.startswith("linux") and sys.platform != "darwin":
        return 0
    try:
        import resource

        return resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    except (ImportError, OSError):
        return 0


def peak_rss_after(before: int) -> int | None:
    if not sys.platform.startswith("linux") and sys.platform != "darwin":
        return None
    try:
        import resource

        current = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    except (ImportError, OSError):
        return None
    # Linux reports KiB; macOS reports bytes.
    divisor = 1 if sys.platform.startswith("linux") else 1024
    return max(0, current - before) // divisor


def measure(
    args: list[str], timeout: float, cwd: pathlib.Path | None = None
) -> dict[str, Any]:
    """Run one command, returning elapsed seconds, peak child RSS and exit code."""
    before = peak_rss_before()
    start = time.perf_counter()
    timed_out = False
    try:
        proc = subprocess.run(
            args,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=timeout,
            cwd=str(cwd) if cwd else None,
            check=False,
        )
        code = proc.returncode
    except subprocess.TimeoutExpired:
        code = -999
        timed_out = True
    except OSError as exc:
        code = -1
        launch_error = str(exc)
    else:
        launch_error = ""
    elapsed = time.perf_counter() - start
    return {
        "seconds": round(elapsed, 4),
        "peak_rss_kib": peak_rss_after(before),
        "exit_code": code,
        "timed_out": timed_out,
        "launch_error": launch_error,
    }


def stats(samples: list[float]) -> dict[str, float]:
    ordered = sorted(samples)
    return {
        "samples": len(samples),
        "min_s": round(ordered[0], 4),
        "median_s": round(statistics.median(ordered), 4),
        "mean_s": round(statistics.fmean(ordered), 4),
        "max_s": round(ordered[-1], 4),
        "stdev_s": round(statistics.stdev(ordered), 4) if len(ordered) > 1 else 0.0,
    }


# ---------------------------------------------------------------------------
# Benchmark run
# ---------------------------------------------------------------------------

def run_suite(
    report: Report,
    binary: str,
    repetitions: int,
    timeout: float,
    mode: str,
    envelope: bool,
    envelope_pages: int,
    envelope_mb: int,
    archive: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    budgets = RELEASE_BUDGETS_S if mode == "release" else QUICK_BUDGETS_S
    results: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="verify-bench-") as temp:
        work = pathlib.Path(temp)
        pdf = work / "typical.pdf"
        pdf.write_bytes(
            build_pdf(
                {
                    "title": "Benchmark Typical",
                    "pages": [{"text": f"Benchmark page {n}"} for n in range(1, 9)],
                }
            )
        )
        gui_binary = pathlib.Path(binary).with_name(
            "my-pdf-utils.exe" if os.name == "nt" else "my-pdf-utils"
        )
        commands: dict[str, list[str]] = {
            "cold-version": [binary, "--version"],
            "cold-help": [binary, "--help"],
            "inspect-typical": [binary, "inspect", str(pdf), "--json"],
            "merge-typical": [
                binary, "merge", str(pdf), "--pages", "1-4", "--out", "b merged",
                "--out-dir", str(work), "--overwrite",
            ],
            "split-typical": [
                binary, "split", str(pdf), "--every", "2", "--out", "b split",
                "--out-dir", str(work), "--overwrite",
            ],
            "extract-typical": [
                binary, "extract", str(pdf), "--pages", "1,3", "--out", "b extract",
                "--out-dir", str(work), "--overwrite",
            ],
            "rotate-typical": [
                binary, "rotate", str(pdf), "--angle", "90", "--out-dir", str(work),
                "--overwrite",
            ],
            # Informational: a real, timed conversion on the small typical
            # corpus. It is NOT the 2,000-page TXT/HTML/DOCX/XLSX/PDF-A gate.
            "convert-txt-typical": [
                binary, "convert", "txt", str(pdf), "--out", "b convert",
                "--out-dir", str(work), "--overwrite",
            ],
        }
        if gui_binary.is_file():
            commands["gui-smoke-exit"] = [str(gui_binary), "--smoke-exit"]
        else:
            report.pending("gui-smoke-exit", "GUI binary not found next to the CLI binary")

        if envelope:
            envelope_pdf = work / f"envelope-{envelope_pages}p.pdf"
            build_envelope_from(work, envelope_pdf, envelope_pages, envelope_mb)
            commands["inspect-envelope"] = [
                binary, "inspect", str(envelope_pdf), "--json"
            ]
            results["envelope"] = {
                "path": relative(envelope_pdf),
                "pages": envelope_pages,
                "padding_mb": envelope_mb,
                "size_bytes": envelope_pdf.stat().st_size,
            }
        else:
            report.pending("inspect-envelope", "pass --envelope to generate the on-demand corpus")

        for name, command in commands.items():
            samples: list[float] = []
            rss_values: list[int] = []
            codes: list[int] = []
            launch_errors: list[str] = []
            for _ in range(repetitions):
                sample = measure(command, timeout, work)
                samples.append(sample["seconds"])
                codes.append(sample["exit_code"])
                if sample["launch_error"]:
                    launch_errors.append(sample["launch_error"])
                if sample["peak_rss_kib"] is not None:
                    rss_values.append(sample["peak_rss_kib"])
            summary = stats(samples)
            budget = budgets.get(name)
            informational = budget is None
            within = informational or summary["median_s"] <= budget
            all_ok = all(code == 0 for code in codes)
            # Quick mode is a CI smoke measurement only: it never gates a
            # release and its comparison is advisory, never a release PASS.
            if mode == "quick":
                status = ADVISORY if all_ok else "FAIL"
                budget_label = (
                    f"advisory budget {budget}s (NOT a release budget)"
                    if budget is not None
                    else "informational, no published budget (NOT a release result)"
                )
                budget_key = "advisory_within_budget"
            else:
                status = "PASS" if (all_ok and within) else "FAIL"
                budget_label = (
                    "informational (no published budget for this small corpus)"
                    if informational
                    else f"release budget {budget}s"
                )
                budget_key = "within_budget"
            report.add(
                f"benchmark/{name}",
                status,
                f"median {summary['median_s']}s ({budget_label}, mode={mode}), "
                f"exit codes={codes}"
                + (f"; launch errors={launch_errors[:1]}" if launch_errors else ""),
                statistics=summary,
                budget_s=budget,
                budget_kind="advisory" if mode == "quick" else "release",
                peak_rss_kib=max(rss_values) if rss_values else None,
            )
            results[name] = {
                "command": [relative(part) if part.startswith(str(REPO_ROOT)) else part for part in command],
                **summary,
                "budget_s": budget,
                "budget_kind": "advisory" if mode == "quick" else "release",
                budget_key: within,
                "exit_codes": codes,
                "peak_rss_kib": max(rss_values) if rss_values else None,
                "status": status,
            }

    if not archive:  # load_archive already recorded the actionable FAIL
        return results
    for name, ids in ARCHIVED_EVIDENCE.items():
        entries = [archive.get(key) for key in ids]
        missing = [key for key, entry in zip(ids, entries) if entry is None]
        if missing:
            report.fail(name, f"archived budget entries missing: {missing}")
            continue
        detail = "; ".join(
            f"{entry['name']}: {entry['measured']} vs {entry['limit']} ({entry['result']})"
            for entry in entries
            if entry is not None
        )
        report.add(
            name,
            ADVISORY,
            f"archived non-reference evidence, NOT a release PASS: {detail}; "
            f"see {ARCHIVE_REPORT}",
            ids=list(ids),
            evidence=relative(ARCHIVE_JSON),
        )
    for name, reason in MANUAL_PENDING_OPERATIONS:
        report.pending(f"benchmark/{name}", reason)
    return results


def build_envelope_from(work: pathlib.Path, path: pathlib.Path, pages: int, mb: int) -> None:
    """Generate the envelope PDF through the shared fixture builder."""
    from fixtures import Corpus

    corpus = Corpus(
        work,
        {
            "categories": ["envelope"],
            "malformed_count": 120,
            "envelope_pages": pages,
            "envelope_mb": mb,
            "seed": 20260101,
        },
    )
    build_envelope(corpus, pages, mb)
    generated = work / f"envelope-{pages}p.pdf"
    if generated != path:
        generated.replace(path)


def render_markdown(
    report: Report,
    results: dict[str, Any],
    mode: str,
    archive: dict[str, dict[str, Any]],
) -> str:
    lines = [
        "# Verification benchmark report",
        "",
        f"- Mode: `{mode}`"
        + (
            " — **ADVISORY ONLY**: relaxed budgets, not release results and never a release PASS"
            if mode == "quick"
            else " — release budgets from the reference-class machine gate each operation"
        ),
        f"- Reference class: {REFERENCE['cpu_cores']} cores / {REFERENCE['ram_gb']} GB RAM / "
        f"{REFERENCE['storage']} / {REFERENCE['display']}",
        "",
        "## Machine",
        "",
        "```json",
        json.dumps(report.metadata.get("machine", {}), indent=2, sort_keys=True),
        "```",
        "",
        "## Measured operations",
        "",
        "| Operation | Status | Samples | Median (s) | Mean (s) | Max (s) | Budget (s) | Peak RSS (KiB) |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for name, data in results.items():
        if not isinstance(data, dict) or "median_s" not in data:
            continue
        peak = data.get("peak_rss_kib")
        budget = data.get("budget_s")
        if data.get("budget_kind") == "advisory" and budget is not None:
            budget_text = f"{budget} (advisory)"
        else:
            budget_text = str(budget) if budget is not None else "N/A"
        lines.append(
            f"| {name} | {data.get('status', 'N/A')} | {data['samples']} | {data['median_s']} | "
            f"{data['mean_s']} | {data['max_s']} | {budget_text} | "
            f"{peak if peak is not None else 'N/A'} |"
        )
    lines += ["", "## Archived release evidence (non-reference)", ""]
    lines.append(
        f"Source: `{ARCHIVE_REPORT}` (machine-readable: `{relative(ARCHIVE_JSON)}`). "
        "These are real measurements on the documented non-reference host; they "
        "are ADVISORY here, not release PASS results."
    )
    lines.append("")
    for name, ids in ARCHIVED_EVIDENCE.items():
        summary = "; ".join(
            f"{archive[key]['name']}: {archive[key]['measured']} vs "
            f"{archive[key]['limit']} ({archive[key]['result']})"
            for key in ids
            if key in archive
        )
        if summary:
            lines.append(f"- **{name}** — {summary}")
    lines += ["", "## Pending manual / reference gates", ""]
    for name, reason in MANUAL_PENDING_OPERATIONS:
        lines.append(f"- **{name}** — {reason}")
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    add_common_args(parser)
    parser.add_argument("--out", required=True, help="directory for JSON/Markdown reports")
    parser.add_argument("--mode", choices=("quick", "release"), default="quick")
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--envelope", action="store_true")
    parser.add_argument("--envelope-pages", type=int, default=2000)
    parser.add_argument("--envelope-mb", type=int, default=0)
    args = parser.parse_args(argv)

    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    report = Report("benchmark")
    report.metadata["mode"] = args.mode
    report.metadata["machine"] = machine_info()
    archive = load_archive(report)
    # Resolve before any child process is started with a different cwd: the
    # benchmark intentionally runs commands from a temporary work directory.
    binary = str(pathlib.Path(args.mpdfu).resolve())
    if not pathlib.Path(binary).is_file():
        report.fail("binary", f"not found: {binary}")
        return report.finish(args.report_json or str(out / "benchmark-summary.json"))

    results = run_suite(
        report,
        binary,
        max(1, args.repetitions),
        args.timeout,
        args.mode,
        args.envelope,
        args.envelope_pages,
        args.envelope_mb,
        archive,
    )
    report.metadata["results"] = results
    summary_path = out / "benchmark-summary.json"
    markdown_path = out / "benchmark-report.md"
    markdown_path.write_text(
        render_markdown(report, results, args.mode, archive), encoding="utf-8"
    )
    print(f"wrote report: {relative(markdown_path)}")
    # Keep the documented in-directory summary and also honour --report-json
    # so aggregate runners can verify the advertised path exists.
    if args.report_json and pathlib.Path(args.report_json) != summary_path:
        summary_path.write_text(
            json.dumps(report.to_dict(), indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
    return report.finish(args.report_json or str(summary_path))


if __name__ == "__main__":
    raise SystemExit(main())
