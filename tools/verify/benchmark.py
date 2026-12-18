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

Operations that cannot be measured in this build are reported PENDING with a
reason, never fabricated: GUI first-page render, cancel acknowledgement,
UI-thread stall, OCR, conversion, batch cadence and session restore.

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

from verify_common import ADVISORY, PENDING, REPO_ROOT, Report, add_common_args, relative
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

PENDING_OPERATIONS = [
    (
        "gui-first-page",
        "The reader renders pages and caches textures, but this harness has no "
        "in-process first-page timing hook; the <=2 s median/10-open gate needs "
        "a GUI instrumentation build (manual gate)",
    ),
    (
        "cancel-acknowledgement",
        "Cooperative cancellation is implemented and covered by JobManager "
        "regression tests; this harness does not time the <=1 s acknowledgement "
        "or the <=5 s clean termination on a real long operation (manual gate)",
    ),
    (
        "ui-thread-stall",
        "The <=100 ms UI-thread bound during a 500 MB conversion needs an "
        "interactive event-loop instrumentation harness (manual gate)",
    ),
    (
        "ocr-100-pages",
        "OCR is implemented through the local offline helper; the <=300 s gate "
        "for 100 scanned pages at 300 dpi needs a scanned-page corpus and is not "
        "measured here (manual gate)",
    ),
    (
        "conversion-2000-pages",
        "TXT/HTML/DOCX/XLSX/PDF-A conversion is implemented; only a small "
        "typical-document convert is timed below, not the 2,000-page envelope "
        "gate (manual gate)",
    ),
    (
        "batch-cadence",
        "Batch per-item statuses and reports are covered by engine/CLI tests; "
        "this harness does not timestamp stderr/--json flush intervals on a "
        ">=60 s real batch (manual gate)",
    ),
    (
        "session-restore",
        "Reader session persistence/restore is implemented and covered by GUI "
        "tests; this harness does not time restoring 10 tabs (manual gate)",
    ),
    (
        "search-2000-pages",
        "Whole-document text search lives in the reader/engine, not the CLI; "
        "the <=5 s gate needs an in-process harness (manual gate)",
    ),
    (
        "memory-2000-4000-pages",
        "Peak RSS is read from getrusage on Unix; that API is unavailable on "
        "Windows, so no peak-RSS number is fabricated here. The <=4 GB / no-OOM "
        "gates need a reference-class Unix run or OS instrumentation (manual gate)",
    ),
]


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
                budget_label = f"advisory budget {budget}s (NOT a release budget)"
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

    for name, reason in PENDING_OPERATIONS:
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


def render_markdown(report: Report, results: dict[str, Any], mode: str) -> str:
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
    lines += ["", "## Pending operations", ""]
    for name, reason in PENDING_OPERATIONS:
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
    )
    report.metadata["results"] = results
    summary_path = out / "benchmark-summary.json"
    markdown_path = out / "benchmark-report.md"
    markdown_path.write_text(render_markdown(report, results, args.mode), encoding="utf-8")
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
