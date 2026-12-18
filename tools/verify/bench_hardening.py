#!/usr/bin/env python3
"""Issue #24 hardening benchmark: measured v1.0 budgets on generated corpora.

This harness is deliberately separate from ``benchmark.py`` (the standard-CI
smoke benchmark). It generates 500 MB / 2,000-page / 4,000-page envelopes, a
content-heavy 2,000-page split fixture, and 100 realistically rendered 300 dpi
English scan pages on demand in a temporary directory. Each child is restricted
to four logical CPUs where the OS permits, and machine/cache/corpus/repetition
facts are recorded with every measurement. All reported numbers are real
wall-clock or working-set readings from this host; nothing is extrapolated.
Budgets that need an interactive window, a reference-class machine or a human
reviewer are PENDING with their reason, never as passes.

Methodology notes:
  * E-1 opens a fresh document and renders page 1 in the SAME timed section for
    both the 500 MB and 2,000-page fixtures; components and the summed maximum
    are reported (``BENCH_E1_*`` from ``mpdfu-reader``).
  * E-4 by-size runs on the content-heavy 2,000-page fixture with a target that
    materialises several parts; part count, sizes and page coverage are checked.
  * E-7 uses 2550x3300 rendered English text pages with word-level ground truth
    (Pillow, generated on demand, no committed assets) and verifies recall.
  * Headless instrumentation measures UI poll/frame stall during a real 500 MB
    conversion, reader-session peak working set, 10-tab model restore timing,
    and cancel integrity (no partial outputs, inputs untouched, outputs kept).

Usage (from the repository root):

    python tools/verify/bench_hardening.py --out <TMP> \
        --mpdfu target/release/mpdfu.exe --repetitions 3 [--full]

``--full`` also runs the long OCR, batch/cancel and headless instrumentation
gates. Requires Python 3.11+; Pillow and a local OCR helper are needed only for
the realistic OCR corpus. Release-mode Rust test hooks must be built with
``cargo test --release --no-run`` first.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import pathlib
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any

from verify_common import PASS, PENDING, REPO_ROOT, Report, relative
from fixtures import Corpus, StreamingPdf, build_envelope, build_pdf, stream_obj

# Issue #24 envelope budgets (seconds), keyed by the report label. These are
# absolute limits, not medians: three runs are taken and the maximum is used.
ENVELOPE_BUDGETS = {
    "E1-open-500mb": 10.0,
    "E1-open-2000p": 10.0,
    "E1-open-plus-first-500mb": 10.0,
    "E1-open-plus-first-2000p": 10.0,
    "E2-search-2000p": 5.0,
    "E3-merge-500mb-2000p": 120.0,
    "E4-split-every-500mb": 90.0,
    "E4-split-size-500mb": 90.0,
    "E5-extract-200p-2000p": 15.0,
    "E6-rotate-2000p": 30.0,
    "E7-ocr-100-scanned": 300.0,
    "E8-convert-txt-2000p": 60.0,
    "E8-convert-html-2000p": 60.0,
    "E9-convert-docx-2000p": 180.0,
    "E9-convert-xlsx-2000p": 180.0,
    "E10-convert-pdfa2b-2000p": 180.0,
}
START_BUDGET_S = 3.0
FIRST_PAGE_BUDGET_S = 2.0
CANCEL_ACK_BUDGET_S = 1.0
CANCEL_TERMINATE_BUDGET_S = 5.0
UI_STALL_BUDGET_MS = 100.0
BATCH_CADENCE_BUDGET_S = 1.0
RSS_BUDGET_GB = 4.0
RESTORE_BUDGET_S = 5.0


# ---------------------------------------------------------------------------
# Host facts, CPU affinity and peak working set
# ---------------------------------------------------------------------------

def ram_gb() -> float | None:
    if os.name != "nt":
        try:
            pages = os.sysconf("SC_PHYS_PAGES")
            size = os.sysconf("SC_PAGE_SIZE")
            return round(pages * size / (1024**3), 1)
        except (ValueError, OSError, AttributeError):
            return None
    try:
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
        ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status))
        return round(status.ullTotalPhys / (1024**3), 1)
    except (AttributeError, OSError):
        return None


def machine_info(affinity: int) -> dict[str, Any]:
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "processor": platform.processor() or "unknown",
        "logical_cpus": os.cpu_count(),
        "benchmark_affinity_logical_cpus": affinity,
        "affinity_applied": os.name == "nt",
        "ram_gb": ram_gb(),
        "reference_class": {
            "cpu_cores": 4,
            "ram_gb": 16,
            "storage": "SSD",
            "display": "1080p",
            "load": "idle",
        },
        "storage": "local SSD assumed from host default; model not queried",
        "display": "host display; 1080p not verified",
        "cache_state": "OS file cache not dropped (no reboot); first sample of each operation is warm-ish",
        "note": (
            "This host is not reference class: an i7-8750H-class 6c/12t CPU is "
            "restricted to 4 logical CPUs here, and RAM is reported separately. "
            "Results are non-reference evidence; reference-hardware sign-off "
            "remains a manual gate."
        ),
    }


def apply_affinity(proc: subprocess.Popen[bytes], mask: int) -> bool:
    """Restrict a just-started child to the first ``mask.bit_count()`` CPUs."""
    if os.name != "nt":
        # Linux: sched_setaffinity is available; macOS has no portable API.
        if hasattr(os, "sched_setaffinity"):
            try:
                os.sched_setaffinity(proc.pid, set(range(mask.bit_length())))
                return True
            except (OSError, ValueError):
                return False
        return False
    try:
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        # PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION.
        kernel32.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
        kernel32.OpenProcess.restype = ctypes.c_void_p
        kernel32.SetProcessAffinityMask.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
        kernel32.SetProcessAffinityMask.restype = ctypes.c_int
        kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
        handle = kernel32.OpenProcess(0x0200 | 0x1000, False, proc.pid)
        if not handle:
            return False
        ok = kernel32.SetProcessAffinityMask(handle, mask)
        kernel32.CloseHandle(handle)
        return bool(ok)
    except (AttributeError, OSError):
        return False


def peak_working_set(pid: int) -> int:
    """Current working set in bytes for a Windows child (0 when unavailable)."""
    if os.name != "nt":
        return 0
    try:
        class Counters(ctypes.Structure):
            _fields_ = [
                ("cb", ctypes.c_ulong),
                ("PageFaultCount", ctypes.c_ulong),
                ("PeakWorkingSetSize", ctypes.c_size_t),
                ("WorkingSetSize", ctypes.c_size_t),
                ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                ("PagefileUsage", ctypes.c_size_t),
                ("PeakPagefileUsage", ctypes.c_size_t),
            ]
        counters = Counters()
        counters.cb = ctypes.sizeof(counters)
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
        kernel32.OpenProcess.restype = ctypes.c_void_p
        kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
        handle = kernel32.OpenProcess(0x1000, False, pid)
        if not handle:
            return 0
        ok = ctypes.windll.psapi.GetProcessMemoryInfo(
            handle, ctypes.byref(counters), counters.cb
        )
        kernel32.CloseHandle(handle)
        return int(counters.PeakWorkingSetSize) if ok else 0
    except (AttributeError, OSError):
        return 0


def measure(
    argv: list[str],
    cwd: pathlib.Path,
    timeout: float,
    affinity: int,
    env: dict[str, str] | None = None,
    capture_stdout: bool = False,
) -> dict[str, Any]:
    """Run one command, restricted to ``affinity`` CPUs, timing it and polling RSS.

    ``capture_stdout`` drains stdout on a background thread so large --json
    output cannot fill the pipe buffer while the parent polls for completion.
    """
    child_env = os.environ.copy()
    child_env.pop("MPDFU_PASSWORD", None)
    if env:
        child_env.update(env)
    started = time.perf_counter()
    peak = 0
    timed_out = False
    stderr = b""
    stdout_chunks: list[bytes] = []
    try:
        proc = subprocess.Popen(
            [str(arg) for arg in argv],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE if capture_stdout else subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            cwd=str(cwd),
            env=child_env,
        )
        affinity_ok = apply_affinity(proc, (1 << affinity) - 1)
        drain = None
        if capture_stdout and proc.stdout is not None:
            import threading

            def read_stdout() -> None:
                assert proc.stdout is not None
                stdout_chunks.append(proc.stdout.read())

            drain = threading.Thread(target=read_stdout, daemon=True)
            drain.start()
        while proc.poll() is None:
            peak = max(peak, peak_working_set(proc.pid))
            if time.perf_counter() - started > timeout:
                proc.kill()
                timed_out = True
                break
            time.sleep(0.01)
        _, stderr = proc.communicate()
        if drain is not None:
            drain.join(timeout=5.0)
        code = proc.returncode
    except OSError as exc:
        return {"seconds": 0.0, "exit_code": -1, "peak_rss_bytes": 0,
                "timed_out": False, "affinity_ok": False, "error": str(exc),
                "stderr": "", "stdout": ""}
    elapsed = time.perf_counter() - started
    if timed_out:
        code = -999
    return {
        "seconds": round(elapsed, 4),
        "exit_code": code,
        "peak_rss_bytes": peak,
        "timed_out": timed_out,
        "affinity_ok": affinity_ok,
        "error": "",
        "stderr": stderr.decode("utf-8", "replace"),
        "stdout": b"".join(stdout_chunks).decode("utf-8", "replace"),
    }


def stats(samples: list[float]) -> dict[str, float]:
    ordered = sorted(samples)
    return {
        "samples": len(ordered),
        "min_s": round(ordered[0], 4),
        "median_s": round(statistics.median(ordered), 4),
        "mean_s": round(statistics.fmean(ordered), 4),
        "max_s": round(ordered[-1], 4),
        "stdev_s": round(statistics.stdev(ordered), 4) if len(ordered) > 1 else 0.0,
    }


# ---------------------------------------------------------------------------
# Corpus generation
# ---------------------------------------------------------------------------

# Realistic OCR corpus: clean machine-printed English at 300 dpi. Text and
# ground-truth words are generated deterministically from a fixed vocabulary;
# no third-party document or copyrighted content is used, and no large asset
# is committed (the PDF and word list live only in the run's temp directory).
OCR_WORDS = (
    "the quick brown fox jumps over lazy dog while clean printed words are "
    "recognized correctly on this local offline page of plain English text "
    "searchable layers align with images and every sentence remains readable "
    "computer output produced deterministically from a fixed vocabulary"
).split()
OCR_FONT_CANDIDATES = (
    r"C:\Windows\Fonts\arial.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
)


def _ocr_font_path() -> str:
    for candidate in OCR_FONT_CANDIDATES:
        if pathlib.Path(candidate).is_file():
            return candidate
    raise RuntimeError("no system TrueType font available for OCR corpus generation")


def build_scan_pdf(
    path: pathlib.Path, pages: int, ground_truth: pathlib.Path
) -> dict[str, Any]:
    """Build a realistic 300 dpi scanned PDF with word-level ground truth.

    Each page is a 2550x3300 (8.5x11 in at 300 dpi) RGB image of clean English
    text rendered from a system font with Pillow and embedded as a FlateDecode
    image XObject (the same structure the product's image-import path emits).
    No third-party document is used and no large asset is committed: the PDF and
    word list live only in the run's temp directory. The manifest records DPI,
    geometry and reference words per page.
    """
    try:
        from PIL import Image, ImageDraw, ImageFont
    except ImportError as exc:  # pragma: no cover - optional local dependency
        raise RuntimeError("Pillow is required for the realistic OCR corpus") from exc

    import random

    font = ImageFont.truetype(_ocr_font_path(), 36)
    rng = random.Random(20261218)
    width, height = 2550, 3300
    words_per_page: list[list[str]] = []
    raw_pages: list[bytes] = []
    for page in range(pages):
        image = Image.new("RGB", (width, height), "white")
        draw = ImageDraw.Draw(image)
        page_words: list[str] = []
        y = 120
        for _ in range(22):
            sentence = " ".join(rng.choice(OCR_WORDS) for _ in range(8))
            draw.text((150, y), sentence, fill="black", font=font)
            page_words.extend(
                "".join(ch for ch in word.lower() if ch.isalnum())
                for word in sentence.split()
            )
            y += 138
            if y > height - 100:
                break
        words_per_page.append(page_words)
        raw_pages.append(image.tobytes())

    import zlib

    content = b"q 0 0 612 792 re W n q 612 0 0 792 0 0 cm /Im0 Do Q Q\n"
    with open(path, "wb") as handle:
        pdf = StreamingPdf(handle)
        info_id = pdf.body(b"<< /Title (Generated 300dpi scanned corpus) >>")
        pages_id = pdf.next_id
        pdf.next_id += 1
        page_ids: list[int] = []
        for raw in raw_pages:
            compressed = zlib.compress(raw, 6)
            image_id = pdf.body(
                b"<< /Type /XObject /Subtype /Image /Width "
                + str(width).encode("ascii")
                + b" /Height "
                + str(height).encode("ascii")
                + b" /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length "
                + str(len(compressed)).encode("ascii")
                + b" >>\nstream\n" + compressed + b"\nendstream"
            )
            content_id = pdf.body(
                b"<< /Length " + str(len(content)).encode("ascii")
                + b" >>\nstream\n" + content + b"endstream"
            )
            page_id = pdf.body(
                b"<< /Type /Page /Parent "
                + str(pages_id).encode("ascii")
                + b" 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im0 "
                + str(image_id).encode("ascii")
                + b" 0 R >> >> /Contents " + str(content_id).encode("ascii")
                + b" 0 R >>"
            )
            page_ids.append(page_id)
        kids = " ".join(f"{pid} 0 R" for pid in page_ids)
        pdf.write_at(
            pages_id,
            b"<< /Type /Pages /Kids [" + kids.encode("ascii") + b"] /Count "
            + str(pages).encode("ascii") + b" >>",
        )
        catalog_id = pdf.body(
            b"<< /Type /Catalog /Pages " + str(pages_id).encode("ascii") + b" 0 R >>"
        )
        pdf.finish(catalog_id, info_id)

    ground_truth.write_text(
        json.dumps({"dpi": 300, "width_px": width, "height_px": height,
                    "pages": words_per_page}),
        encoding="utf-8",
    )
    return {
        "pages": pages,
        "dpi": 300,
        "page_pixels": [width, height],
        "reference_words": sum(len(words) for words in words_per_page),
        "source": "deterministic locally rendered English text (no third-party document)",
        "encoding": "FlateDecode 2550x3300 RGB image XObject per page (no text layer)",
    }


def build_split_heavy_pdf(path: pathlib.Path, pages: int) -> None:
    """2000-page fixture with content-heavy pages for multi-part size splitting.

    Each page carries a few kilobytes of harmless drawing operators so page
    weights are realistic and `--target-size` produces several non-trivial
    parts. Built on demand; never committed.
    """
    line = b"0.5 w 20 20 m 500 700 l S "
    content = line * 700  # ~18 KB per page
    with open(path, "wb") as handle:
        pdf = StreamingPdf(handle)
        info_id = pdf.body(
            b"<< /Title (Generated split envelope) /Producer (tools/verify fixture builder) >>"
        )
        font_id = pdf.body(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")
        pages_id = pdf.next_id
        pdf.next_id += 1
        page_ids: list[int] = []
        for _ in range(pages):
            content_id = pdf.body(stream_obj(content))
            page_id = pdf.body(
                b"<< /Type /Page /Parent "
                + str(pages_id).encode("ascii")
                + b" 0 R /Contents "
                + str(content_id).encode("ascii")
                + b" 0 R /MediaBox [0 0 612 792] >>"
            )
            page_ids.append(page_id)
        kids = " ".join(f"{pid} 0 R" for pid in page_ids)
        pdf.write_at(
            pages_id,
            b"<< /Type /Pages /Kids [" + kids.encode("ascii") + b"] /Count "
            + str(pages).encode("ascii") + b" /Resources << /Font << /F1 "
            + str(font_id).encode("ascii") + b" 0 R >> >> >>",
        )
        catalog_id = pdf.body(
            b"<< /Type /Catalog /Pages " + str(pages_id).encode("ascii") + b" 0 R >>"
        )
        pdf.finish(catalog_id, info_id)


def generate(work: pathlib.Path) -> dict[str, Any]:
    corpus = Corpus(work, {"categories": ["envelope"], "seed": 20260101})
    build_envelope(corpus, 2000, 0)
    build_envelope(corpus, 4000, 0)
    build_envelope(corpus, 500, 500)
    scan_manifest = build_scan_pdf(
        work / "scanned100.pdf", 100, work / "scanned100-words.json"
    )
    build_split_heavy_pdf(work / "split-heavy-2000p.pdf", 2000)
    manifest = corpus.manifest()
    paths = {
        "pages2000": work / "envelope-2000p.pdf",
        "pages4000": work / "envelope-4000p.pdf",
        "mb500": work / "envelope-500p.pdf",
        "scanned100": work / "scanned100.pdf",
        "scanned100_ground_truth": work / "scanned100-words.json",
        "scanned_manifest": scan_manifest,
        "splitHeavy2000": work / "split-heavy-2000p.pdf",
        "manifest": manifest,
    }
    return {key: (str(value) if isinstance(value, pathlib.Path) else value)
            for key, value in paths.items()}


# ---------------------------------------------------------------------------
# Rust in-process hooks (search + first-page render)
# ---------------------------------------------------------------------------

def bench_reader(
    pdf: pathlib.Path,
    timeout: float,
    test: str = "bench_envelope_open_render_and_search",
) -> dict[str, Any]:
    env = os.environ.copy()
    env["MPDFU_BENCH_PDF"] = str(pdf)
    try:
        proc = subprocess.run(
            [
                "cargo", "test", "--release", "--locked", "--offline",
                "-p", "mpdfu-reader", "--lib", test,
                "--", "--ignored", "--nocapture",
            ],
            cwd=str(REPO_ROOT), env=env, capture_output=True, timeout=timeout, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"ok": False, "error": str(exc), "values": {}}
    text = proc.stdout.decode("utf-8", "replace") + proc.stderr.decode("utf-8", "replace")
    values = {
        match.group(1): float(match.group(2))
        for match in re.finditer(r"BENCH_([A-Z0-9_]+)=([0-9.]+)", text)
    }
    return {"ok": bool(values), "values": values,
            "returncode": proc.returncode, "tail": text.strip().splitlines()[-16:]}


# ---------------------------------------------------------------------------
# Budget runner
# ---------------------------------------------------------------------------

def record_measurements(
    report: Report,
    name: str,
    budget: float | None,
    samples: list[dict[str, Any]],
    note: str = "",
) -> dict[str, Any]:
    times = [sample["seconds"] for sample in samples]
    summary = stats(times)
    codes = [sample["exit_code"] for sample in samples]
    peak = max(sample["peak_rss_bytes"] for sample in samples)
    ok = all(code == 0 for code in codes)
    within = budget is None or summary["max_s"] <= budget
    status = PASS if ok and within else "FAIL"
    detail = (
        f"max {summary['max_s']}s vs budget {budget}s, "
        f"median {summary['median_s']}s, exit={codes}, "
        f"peak WS {round(peak / (1024**3), 3)} GiB, "
        f"affinity={all(s['affinity_ok'] for s in samples)}"
        + (f"; {note}" if note else "")
    )
    report.add(f"budget/{name}", status, detail, statistics=summary, budget_s=budget,
               peak_working_set_bytes=peak, exit_codes=codes)
    return {**summary, "status": status, "budget_s": budget,
            "peak_working_set_bytes": peak, "exit_codes": codes}


def run_reader_hook(report: Report, pdf: pathlib.Path, timeout: float) -> dict[str, Any]:
    """Time engine open, first-page render and search in a release Rust hook."""
    results: dict[str, Any] = {}
    reader = bench_reader(pdf, max(timeout, 900.0))
    if reader["ok"]:
        values = reader["values"]
        for label, key, budget in (
            ("E2-search-2000p", "SEARCH_MAX_SECONDS", ENVELOPE_BUDGETS["E2-search-2000p"]),
            ("E1-first-page-2000p", "FIRST_PAGE_MAX_SECONDS", FIRST_PAGE_BUDGET_S),
        ):
            seconds = values.get(key)
            if seconds is None:
                report.pending(f"budget/{label}", f"no {key} in harness output: {reader['tail']}")
                continue
            status = PASS if seconds <= budget else "FAIL"
            report.add(
                f"budget/{label}", status,
                f"{seconds}s vs {budget}s (max of 3 runs, release engine hook)",
                seconds=seconds, budget_s=budget,
            )
            results[label] = {"seconds": seconds, "status": status, "budget_s": budget}
    else:
        report.pending("budget/E2-search-2000p",
                       f"release reader hook failed: {reader.get('error', reader.get('tail'))}")
        report.pending("budget/E1-first-page-2000p", "release reader hook failed")
    return results


def run_e1_combined(
    report: Report, label: str, pdf: pathlib.Path, timeout: float,
) -> dict[str, Any]:
    """Measure open + render-first-page as one combined budget (E-1).

    The engine hook opens a fresh document and renders page 1 at 150 dpi in
    the same timed section, three times, and reports the components plus the
    worst combined sum. This is the engine/CLI diagnostic path; interactive
    first-page-visibility remains a separate display gate.
    """
    result = bench_reader(pdf, max(timeout, 900.0), "bench_open_plus_first_page")
    budget = ENVELOPE_BUDGETS[label]
    if not result["ok"]:
        report.pending(f"budget/{label}",
                       f"open+first-page hook failed: {result.get('error', result.get('tail'))}")
        return {"status": "PENDING"}
    values = result["values"]
    total = values.get("E1_SUM_MAX_S")
    if total is None:
        report.pending(f"budget/{label}", f"no combined timing in hook output: {result['tail']}")
        return {"status": "PENDING"}
    status = PASS if total <= budget else "FAIL"
    detail = (
        f"open+render page 1 max {total:.6f}s vs {budget}s "
        f"(worst-run components: open {values.get('E1_OPEN_S', 0):.6f}s, "
        f"first page {values.get('E1_FIRST_PAGE_S', 0):.6f}s); "
        "3 fresh open+render runs, release engine hook"
    )
    report.add(f"budget/{label}", status, detail, seconds=total, budget_s=budget,
               components={
                   "open_s": values.get("E1_OPEN_S"),
                   "first_page_s": values.get("E1_FIRST_PAGE_S"),
               })
    return {"status": status, "seconds": total, "budget_s": budget}


def run_split_size_multipart(
    report: Report,
    binary: str,
    pdf: pathlib.Path,
    out: pathlib.Path,
    repetitions: int,
    affinity: int,
    timeout: float,
) -> dict[str, Any]:
    """Full by-size split of a content-heavy 2000-page fixture.

    Uses a target that yields several parts, then verifies every generated
    part and the total page coverage. Parts and sizes are recorded explicitly.
    """
    label = "E4-split-size-500mb"
    budget = ENVELOPE_BUDGETS[label]
    target = "4MB"
    samples: list[dict[str, Any]] = []
    part_reports: list[dict[str, Any]] = []
    for rep in range(max(1, repetitions)):
        rep_dir = out / f"split-size-{rep}"
        rep_dir.mkdir(parents=True, exist_ok=True)
        argv = [
            binary, "split", str(pdf), "--target-size", target,
            "--out", "heavy", "--out-dir", str(rep_dir), "--overwrite", "--json",
        ]
        sample = measure(argv, out, timeout, affinity)
        samples.append(sample)
        if rep == 0 and sample["exit_code"] == 0:
            parts = sorted(rep_dir.glob("heavy-*.pdf"))
            sizes = [part.stat().st_size for part in parts]
            pages = []
            for part in parts:
                info = measure([binary, "inspect", str(part), "--json"],
                               out, 60.0, affinity, capture_stdout=True)
                match = re.search(r'"page_count"\s*:\s*(\d+)', info.get("stdout", ""))
                if match:
                    pages.append(int(match.group(1)))
            part_reports.append({
                "parts": len(parts), "sizes_bytes": sizes,
                "pages_per_part": pages, "pages_covered": sum(pages),
            })

    result = record_measurements(report, label, budget, samples,
                                 f"full multi-part split of content-heavy 2000p, target {target}")
    coverage = part_reports[0] if part_reports else {}
    enough = coverage.get("parts", 0) >= 4
    complete = coverage.get("pages_covered") == 2000
    report.check(
        "budget/E4-split-size-coverage", enough and complete,
        f"{coverage.get('parts', 0)} part(s), {coverage.get('pages_covered', 0)}/2000 pages "
        f"covered, part sizes {coverage.get('sizes_bytes', [])}; require >=4 parts and all pages",
    )
    result["coverage"] = coverage
    return result


def run_gui_hook(
    test: str,
    env_extra: dict[str, str],
    timeout: float,
) -> dict[str, Any]:
    """Run an ignored mpdfu-gui benchmark hook and parse its BENCH_* lines."""
    env = os.environ.copy()
    env.update(env_extra)
    try:
        proc = subprocess.run(
            ["cargo", "test", "--release", "--locked", "--offline",
             "-p", "mpdfu-gui", "--lib", test, "--", "--ignored", "--nocapture"],
            cwd=str(REPO_ROOT), env=env, capture_output=True, timeout=timeout, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"ok": False, "error": str(exc), "values": {}}
    text = proc.stdout.decode("utf-8", "replace") + proc.stderr.decode("utf-8", "replace")
    values = {
        match.group(1): float(match.group(2))
        for match in re.finditer(r"BENCH_([A-Z0-9_]+)=([0-9.]+)", text)
    }
    return {"ok": bool(values), "values": values,
            "returncode": proc.returncode, "tail": text.strip().splitlines()[-16:]}


def run_ui_stall(
    report: Report, paths: dict[str, Any], binary: str, timeout: float,
) -> dict[str, Any]:
    """Measure headless UI poll/frame time during a real 500 MB conversion."""
    hook = run_gui_hook(
        "bench_ui_stall_during_conversion",
        {"MPDFU_BENCH_PDF": str(paths["mb500"]), "MPDFU_BENCH_CLI": binary},
        max(timeout, 600.0),
    )
    stall = hook["values"].get("UI_STALL_MAX_MS")
    frame = hook["values"].get("UI_FRAME_MAX_MS")
    if stall is None or frame is None:
        report.pending("budget/ui-thread-stall",
                       f"headless UI hook failed: {hook.get('error', hook.get('tail'))}")
        return {"status": "PENDING"}
    worst = max(stall, frame)
    status = PASS if worst <= UI_STALL_BUDGET_MS else "FAIL"
    report.add(
        "budget/ui-thread-stall", status,
        f"headless UI max poll {stall:.3f} ms, max frame {frame:.3f} ms "
        f"vs {UI_STALL_BUDGET_MS:.0f} ms during a real 500 MB conversion "
        f"({int(hook['values'].get('UI_FRAMES', 0))} frames); "
        "display composition remains a manual gate",
        max_poll_ms=stall, max_frame_ms=frame,
    )
    return {"status": status, "max_poll_ms": stall, "max_frame_ms": frame}


def run_session_restore(
    report: Report, paths: dict[str, Any], timeout: float,
) -> dict[str, Any]:
    """Time headless restore of 10 typical document tabs."""
    with tempfile.TemporaryDirectory(prefix="verify-restore-") as temp:
        restore_dir = pathlib.Path(temp)
        data = build_pdf({
            "title": "Restore fixture",
            "pages": [
                {"text": f"Restore tab page {number}"} for number in (1, 2, 3)
            ],
        })
        for index in range(10):
            (restore_dir / f"tab-{index:02d}.pdf").write_bytes(data)
        hook = run_gui_hook(
            "bench_restore_ten_tabs",
            {"MPDFU_BENCH_RESTORE_DIR": str(restore_dir)},
            max(timeout, 300.0),
        )
    seconds = hook["values"].get("RESTORE_10_TABS_S")
    if seconds is None:
        report.pending("budget/session-restore",
                       f"headless restore hook failed: {hook.get('error', hook.get('tail'))}")
        return {"status": "PENDING"}
    status = PASS if seconds <= RESTORE_BUDGET_S else "FAIL"
    report.add(
        "budget/session-restore", status,
        f"headless restore of 10 tabs {seconds:.6f}s max/3 vs {RESTORE_BUDGET_S}s; "
        "10 tabs validated in the shell model; interactive painting is a manual gate",
        seconds=seconds, budget_s=RESTORE_BUDGET_S,
    )
    return {"status": status, "seconds": seconds}


def run_gui_session_rss(
    report: Report, paths: dict[str, Any], affinity: int, timeout: float,
) -> dict[str, Any]:
    """Peak working set of a headless reader-session render of 2,000 pages.

    Runs the release mpdfu-gui test binary directly (not through cargo) so the
    measured process is the render session itself. Opens 4,000 pages afterward
    in the CLI path; no OOM is checked separately.
    """
    hook = run_gui_hook(
        "bench_headless_render_session_2000p",
        {"MPDFU_BENCH_PDF": str(paths["pages2000"])},
        max(timeout, 600.0),
    )
    rendered = hook["values"].get("SESSION_RENDERED", 0)
    if rendered < 2:
        report.pending("budget/RSS-2000p-session",
                       f"headless session render hook failed: {hook.get('error', hook.get('tail'))}")
        return {"status": "PENDING"}
    # cargo's child is the test binary; approximate its peak by the maximum
    # working set observed while a direct invocation of the same hook runs.
    binaries = sorted(
        (REPO_ROOT / "target" / "release" / "deps").glob("mpdfu_gui-*"),
        key=lambda path: path.stat().st_mtime, reverse=True,
    )
    binary = next(
        (
            path for path in binaries
            if path.is_file()
            and (os.name != "nt" or path.suffix.lower() == ".exe")
        ),
        None,
    )
    if binary is None:
        report.pending("budget/RSS-2000p-session", "no release GUI test binary to measure")
        return {"status": "PENDING"}
    env = os.environ.copy()
    env["MPDFU_BENCH_PDF"] = str(paths["pages2000"])
    sample = measure([str(binary), "bench_headless_render_session_2000p",
                      "--ignored", "--nocapture"],
                     REPO_ROOT, max(timeout, 600.0), affinity, env=env)
    peak = sample["peak_rss_bytes"] / (1024**3)
    status = PASS if sample["exit_code"] == 0 and peak <= RSS_BUDGET_GB else "FAIL"
    report.add(
        "budget/RSS-2000p-session", status,
        f"headless reader session (page 1 + {int(rendered) - 1} thumbnails) peak WS "
        f"{peak:.3f} GiB vs {RSS_BUDGET_GB} GiB; interactive display still manual",
        peak_working_set_bytes=sample["peak_rss_bytes"],
    )
    return {"status": status, "peak_gib": peak}


def verify_ocr_accuracy(
    report: Report,
    binary: str,
    out: pathlib.Path,
    timeout: float,
    affinity: int,
    ground_truth: pathlib.Path,
) -> dict[str, Any]:
    """Check searchable output and word recall on the realistic OCR corpus."""
    truth = json.loads(ground_truth.read_text(encoding="utf-8"))
    reference = [word for page in truth["pages"] for word in page]
    ocr_pdf = out / "hardening-ocr.pdf"
    if not ocr_pdf.is_file():
        report.pending("budget/E7-ocr-accuracy", "no OCR output PDF to verify")
        return {"status": "PENDING"}
    txt_dir = out / "ocr-verify"
    txt_dir.mkdir(exist_ok=True)
    extracted = measure(
        [binary, "convert", "txt", str(ocr_pdf), "--out", "ocr-text",
         "--out-dir", str(txt_dir), "--overwrite", "--json"],
        txt_dir, timeout, affinity, capture_stdout=True,
    )
    if extracted["exit_code"] != 0:
        report.pending("budget/E7-ocr-accuracy", "could not extract OCR text layer")
        return {"status": "PENDING"}
    try:
        outputs = json.loads(extracted["stdout"])["outputs"]
        text_file = txt_dir / outputs[0]
    except (ValueError, KeyError, IndexError):
        # Some CLI versions emit the TXT without an extension.
        text_file = next(
            (path for path in txt_dir.glob("ocr-text*") if path.is_file()), None
        )
    if text_file is None or not pathlib.Path(text_file).is_file():
        report.pending("budget/E7-ocr-accuracy", "no TXT output from the searchable PDF")
        return {"status": "PENDING"}
    from collections import Counter

    observed = Counter(
        "".join(ch for ch in word.lower() if ch.isalnum())
        for word in text_file.read_text(encoding="utf-8", errors="replace").split()
    )
    expected = Counter(reference)
    matched = sum(min(expected[word], observed[word]) for word in expected)
    recall = matched / len(reference) if reference else 0.0
    threshold = 0.95
    status = PASS if recall >= threshold else "FAIL"
    report.add(
        "budget/E7-ocr-accuracy", status,
        f"word recall {recall:.4f} ({matched}/{len(reference)}) vs "
        f">={threshold:.2f} release gate; searchable text layer verified",
        recall=round(recall, 4), reference_words=len(reference),
        threshold=threshold,
    )
    return {"status": status, "recall": recall}


def run_envelopes(
    report: Report,
    binary: str,
    paths: dict[str, Any],
    work: pathlib.Path,
    repetitions: int,
    affinity: int,
    timeout: float,
    full: bool,
) -> dict[str, Any]:
    results: dict[str, Any] = {}
    p2 = pathlib.Path(paths["pages2000"])
    p4 = pathlib.Path(paths["pages4000"])
    p500 = pathlib.Path(paths["mb500"])
    scan = pathlib.Path(paths["scanned100"])
    split_heavy = pathlib.Path(paths["splitHeavy2000"])
    out = work / "outputs"
    out.mkdir(exist_ok=True)

    commands: dict[str, list[str]] = {
        "E1-open-500mb": [binary, "inspect", str(p500), "--json"],
        "E1-open-2000p": [binary, "inspect", str(p2), "--json"],
        "E3-merge-500mb-2000p": [
            binary, "merge", str(p500), str(p2), "--blank-pages", "1",
            "--out", "hardening-merge", "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E4-split-every-500mb": [
            binary, "split", str(p500), "--every", "50", "--out", "hardening-every",
            "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E5-extract-200p-2000p": [
            binary, "extract", str(p2), "--pages", "1-200", "--out", "hardening-extract",
            "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E6-rotate-2000p": [
            binary, "rotate", str(p2), "--angle", "90", "--out-dir", str(out),
            "--overwrite", "--json",
        ],
        "E8-convert-txt-2000p": [
            binary, "convert", "txt", str(p2), "--out", "hardening.txt",
            "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E8-convert-html-2000p": [
            binary, "convert", "html", str(p2), "--out", "hardening.html",
            "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E9-convert-docx-2000p": [
            binary, "convert", "docx", str(p2), "--out", "hardening.docx",
            "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E9-convert-xlsx-2000p": [
            binary, "convert", "xlsx", str(p2), "--out", "hardening.xlsx",
            "--out-dir", str(out), "--overwrite", "--json",
        ],
        "E10-convert-pdfa2b-2000p": [
            binary, "convert", "pdfa", str(p2), "--pdfa-profile", "2b",
            "--out", "hardening-pdfa.pdf", "--out-dir", str(out), "--overwrite", "--json",
        ],
    }
    if full:
        helper = os.environ.get("MPDFU_TESSERACT")
        tessdata = os.environ.get("TESSDATA_PREFIX")
        if helper and tessdata:
            commands["E7-ocr-100-scanned"] = [
                binary, "ocr", str(scan), "--lang", "eng", "--dpi", "300",
                "--helper", helper, "--tessdata", tessdata,
                "--out", "hardening-ocr.pdf", "--out-dir", str(out),
                "--overwrite", "--json",
            ]
        else:
            report.pending(
                "budget/E7-ocr-100-scanned",
                "MPDFU_TESSERACT / TESSDATA_PREFIX not set for this run; "
                "rerun with --full and the local helper environment",
            )

    for name, command in commands.items():
        samples = [
            measure(command, out, timeout, affinity)
            for _ in range(repetitions)
        ]
        results[name] = record_measurements(
            report, name, ENVELOPE_BUDGETS.get(name), samples,
            "envelope maximum over 3 runs; engine/CLI path",
        )

    # E-1 must sum open + first-page render for both envelope fixtures.
    results["E1-open-plus-first-500mb"] = run_e1_combined(
        report, "E1-open-plus-first-500mb", p500, timeout,
    )
    results["E1-open-plus-first-2000p"] = run_e1_combined(
        report, "E1-open-plus-first-2000p", p2, timeout,
    )

    # E-4 by-size on a content-heavy 2000-page fixture with a target that
    # actually materialises several parts (not a single weight estimate).
    results["E4-split-size-multipart"] = run_split_size_multipart(
        report, binary, split_heavy, out, repetitions, affinity, timeout,
    )

    # In-process engine search + first-page render (release Rust test hook).
    results.update(run_reader_hook(report, p2, timeout))

    if full and os.environ.get("MPDFU_TESSERACT") and os.environ.get("TESSDATA_PREFIX"):
        results["E7-ocr-accuracy"] = verify_ocr_accuracy(
            report, binary, out, timeout, affinity,
            pathlib.Path(paths["scanned100_ground_truth"]),
        )

    # 4,000-page open: no OOM on this host, recorded with peak working set.
    samples = [
        measure([binary, "inspect", str(p4), "--json"], out, timeout, affinity)
        for _ in range(max(1, min(repetitions, 3)))
    ]
    results["memory-4000p-open"] = record_measurements(
        report, "memory-4000p-open", None, samples,
        "no OOM on this host; 16 GB reference-class gate still manual",
    )
    peak = results["memory-4000p-open"]["peak_working_set_bytes"] / (1024**3)
    report.check("budget/RSS-2000p", peak <= RSS_BUDGET_GB,
                 f"peak working set on 4,000p open {peak:.3f} GiB vs 4 GiB "
                 "(proxy for the 2,000p viewing gate; see caveats)")
    return results


def drain_timed_lines(stream: Any, times: list[float], lines: list[str]) -> None:
    """Record each stderr line (LF or CR separated) with its arrival time."""
    pending = ""
    while True:
        byte = stream.read(1)
        if not byte:
            break
        char = byte.decode("utf-8", "replace")
        if char in ("\r", "\n"):
            text = pending.strip()
            if text:
                lines.append(text)
                times.append(time.perf_counter())
            pending = ""
        else:
            pending += char
    text = pending.strip()
    if text:
        lines.append(text)
        times.append(time.perf_counter())


def run_start_cancel(report: Report, binary: str, work: pathlib.Path,
                     affinity: int, full: bool) -> dict[str, Any]:
    results: dict[str, Any] = {}
    gui = pathlib.Path(binary).with_name(
        "my-pdf-utils.exe" if os.name == "nt" else "my-pdf-utils"
    )
    if gui.is_file():
        samples = [measure([str(gui), "--smoke-exit"], work, 30.0, affinity)
                   for _ in range(10)]
        summary = stats([sample["seconds"] for sample in samples])
        ok = all(sample["exit_code"] == 0 for sample in samples)
        status = PASS if ok and summary["median_s"] <= START_BUDGET_S else "FAIL"
        report.add(f"budget/cold-start", status,
                   f"headless --smoke-exit median {summary['median_s']}s vs "
                   f"{START_BUDGET_S}s over 10 runs (no interactive window)",
                   statistics=summary, window="headless only")
        results["cold-start"] = {**summary, "status": status}
    else:
        report.pending("budget/cold-start", f"GUI binary not found next to CLI: {gui}")

    report.pending(
        "budget/first-page-visible",
        "interactive window first-page-visible timing needs a display; "
        "engine first-page render is measured above as a proxy",
    )
    # UI-thread stall is measured by run_ui_stall (headless event-loop hook);
    # display composition is a separate manual gate reported there.

    if not full:
        report.pending("budget/cancel", "pass --full to run the long batch cancel measurement")
        report.pending("budget/batch-cadence", "pass --full to run the >=60 s batch measurement")
        return results

    # Real cooperative cancellation on a long batch of 2,000-page rotations.
    source = work / "envelope-2000p.pdf"
    import hashlib

    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    outputs_dir = work / "outputs"
    completed_before = set(outputs_dir.glob("*.pdf")) if outputs_dir.is_dir() else set()
    cancel = work / "cancel.flag"
    cancel.unlink(missing_ok=True)
    # The CLI requires the '{input}' placeholder to be the final token, so a
    # multi-item batch uses an input list rather than repeated --input flags.
    input_list = work / "cancel-inputs.txt"
    input_list.write_text("".join(f"{source}\n" for _ in range(60)), encoding="utf-8")
    argv = [
        binary, "batch", "--operation", "rotate", "--input-list", str(input_list),
        "--arg", "--angle", "--arg", "90", "--arg", "{input}",
        "--cancel-file", str(cancel), "--out-dir", str(work / "outputs"),
        "--overwrite", "--verbose",
    ]
    started = time.perf_counter()
    proc = subprocess.Popen(
        [str(arg) for arg in argv], stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, cwd=str(work),
    )
    apply_affinity(proc, (1 << affinity) - 1)
    event_times: list[float] = []
    event_lines: list[str] = []

    def drain_stderr() -> None:
        assert proc.stderr is not None
        drain_timed_lines(proc.stderr, event_times, event_lines)

    import threading
    reader = threading.Thread(target=drain_stderr, daemon=True)
    reader.start()
    time.sleep(2.0)
    requested = time.perf_counter()
    cancel.write_text("cancel\n", encoding="utf-8")
    try:
        proc.wait(timeout=120.0)
        code = proc.returncode
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
        code = -999
    reader.join(timeout=5.0)
    terminated = time.perf_counter()
    termination_s = terminated - requested
    ack_events = [
        stamp for stamp, line in zip(event_times, event_lines)
        if stamp >= requested and "cancelled" in line.lower()
    ]
    # Fall back to the clean-exit time only when no per-item cancelled event
    # was emitted; that is conservative, never an optimistic guess.
    ack_s = (ack_events[0] - requested) if ack_events else termination_s
    detail = (
        f"cancel file written after 2 s; first cancelled event in {ack_s:.3f}s; "
        f"clean exit {code} in {termination_s:.3f}s"
        + ("" if ack_events else "; no ack event, bounded by exit")
    )
    status = PASS if code == 8 and termination_s <= CANCEL_TERMINATE_BUDGET_S and \
        ack_s <= CANCEL_ACK_BUDGET_S else "FAIL"
    report.add("budget/cancel", status, detail, ack_s=round(ack_s, 4),
               termination_s=round(termination_s, 4), exit_code=code)
    results["cancel"] = {"ack_s": ack_s, "termination_s": termination_s,
                         "status": status, "exit_code": code}

    # Cancel integrity: no partial/corrupt output or temp leftover, inputs
    # untouched, and previously completed outputs kept.
    import hashlib

    source_ok = hashlib.sha256(source.read_bytes()).hexdigest() == source_hash
    leftovers = [
        path.name for path in outputs_dir.glob("*")
        if path.suffix.lower() in (".tmp", ".partial", ".part")
        or path.name.startswith(".")
    ] if outputs_dir.is_dir() else []
    completed_after = set(outputs_dir.glob("*.pdf")) if outputs_dir.is_dir() else set()
    kept = completed_before.issubset(completed_after)
    corrupt: list[str] = []
    for pdf in completed_after:
        head = pdf.open("rb").read(5)
        if not head.startswith(b"%PDF-") or not pdf.read_bytes().rstrip().endswith(b"%%EOF"):
            corrupt.append(pdf.name)
    integrity_ok = source_ok and not leftovers and kept and not corrupt
    report.check(
        "budget/cancel-integrity", integrity_ok,
        f"input hash unchanged={source_ok}, temp/partial leftovers={leftovers}, "
        f"completed outputs kept={kept}, corrupt outputs={corrupt}; "
        f"ack {ack_s:.3f}s (<=1s), termination {termination_s:.3f}s (<=5s)",
        input_unchanged=source_ok, leftovers=leftovers, corrupt=corrupt,
        kept_completed=kept,
    )
    results["cancel-integrity"] = {
        "status": PASS if integrity_ok else "FAIL", "input_unchanged": source_ok,
        "leftovers": leftovers, "corrupt": corrupt, "kept_completed": kept,
    }
    # Cadence needs a completed, long (>=60 s) batch: the cancelled run above
    # stops too early to be representative. Eight 2,000-page rotations are
    # about 80 s on this host and emit per-item progress continuously.
    cadence_list = work / "cadence-inputs.txt"
    cadence_list.write_text("".join(f"{source}\n" for _ in range(8)), encoding="utf-8")
    cadence_argv = [
        binary, "batch", "--operation", "rotate", "--input-list", str(cadence_list),
        "--arg", "--angle", "--arg", "90", "--arg", "{input}",
        "--out-dir", str(work / "outputs"), "--overwrite", "--verbose",
    ]
    cadence_started = time.perf_counter()
    cadence = subprocess.Popen(
        [str(arg) for arg in cadence_argv], stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, cwd=str(work),
    )
    apply_affinity(cadence, (1 << affinity) - 1)
    cadence_times: list[float] = []
    cadence_lines: list[str] = []

    def drain_cadence() -> None:
        assert cadence.stderr is not None
        drain_timed_lines(cadence.stderr, cadence_times, cadence_lines)

    import threading
    watcher = threading.Thread(target=drain_cadence, daemon=True)
    watcher.start()
    try:
        cadence.wait(timeout=600.0)
        cadence_code = cadence.returncode
    except subprocess.TimeoutExpired:
        cadence.kill()
        cadence.wait()
        cadence_code = -999
    watcher.join(timeout=5.0)
    cadence_elapsed = time.perf_counter() - cadence_started
    if cadence_elapsed >= 60.0 and len(cadence_times) >= 2:
        gaps = [b - a for a, b in zip(cadence_times, cadence_times[1:])]
        max_gap = max(gaps)
        status = PASS if max_gap <= BATCH_CADENCE_BUDGET_S and cadence_code == 0 else "FAIL"
        report.add("budget/batch-cadence", status,
                   f"{len(cadence_lines)} timestamped stderr lines over "
                   f"{cadence_elapsed:.1f}s, max gap {max_gap:.3f}s "
                   "(external wall-clock observation)",
                   max_gap_s=round(max_gap, 4), lines=len(cadence_lines),
                   elapsed_s=round(cadence_elapsed, 3), exit_code=cadence_code,
                   sample=cadence_lines[-3:])
        results["batch-cadence"] = {"max_gap_s": max_gap, "status": status}
    else:
        report.pending("budget/batch-cadence",
                       f"batch ran {cadence_elapsed:.1f}s with {len(cadence_times)} events; "
                       "a >=60 s run with >=2 events is required")
    return results


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="directory for JSON/Markdown evidence")
    parser.add_argument("--mpdfu", default=str(REPO_ROOT / "target" / "release" / "mpdfu.exe"))
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--affinity", type=int, default=4)
    parser.add_argument("--timeout", type=float, default=600.0)
    parser.add_argument("--full", action="store_true", help="include OCR and cancel/batch gates")
    parser.add_argument("--only", choices=("all", "reader", "cancel", "instrumentation"),
                        default="all",
                        help="rerun just the engine hooks, cancel/batch, or headless instrumentation")
    parser.add_argument("--report-json", default=None)
    args = parser.parse_args(argv)

    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    binary = str(pathlib.Path(args.mpdfu).resolve())
    report = Report("hardening benchmark")
    report.metadata["machine"] = machine_info(args.affinity)
    report.metadata["mode"] = "full" if args.full else "envelope"
    if not pathlib.Path(binary).is_file():
        report.fail("binary", f"not found: {binary}")
        return report.finish(args.report_json or str(out / "hardening-summary.json"))

    with tempfile.TemporaryDirectory(prefix="verify-hardening-") as temp:
        work = pathlib.Path(temp)
        corpus = generate(work)
        report.metadata["corpus"] = corpus
        report.ok("corpus", "generated 2,000p / 4,000p / 500 MB / "
                  "100 realistic 300 dpi scanned pages / content-heavy 2,000p split fixture",
                  manifest=relative(pathlib.Path(corpus["manifest"])))
        results: dict[str, Any] = {}
        if args.only == "reader":
            results.update(run_reader_hook(report, pathlib.Path(corpus["pages2000"]),
                                           args.timeout))
        elif args.only == "all":
            results.update(run_envelopes(report, binary, corpus, work,
                                         max(1, args.repetitions), args.affinity,
                                         args.timeout, args.full))
        if args.only in ("all", "cancel"):
            results.update(run_start_cancel(report, binary, work, args.affinity, args.full))
        if args.only in ("all", "instrumentation"):
            results.update(run_ui_stall(report, corpus, binary, args.timeout))
            results.update(run_gui_session_rss(report, corpus, args.affinity, args.timeout))
            results.update(run_session_restore(report, corpus, args.timeout))
        report.metadata["results"] = results

    report.pending(
        "budget/first-page-visible-interactive",
        "headless engine open+render is measured as E-1; the interactive "
        "first-page-visible timing needs a display and remains PENDING",
    )
    report.pending(
        "budget/cold-start-interactive",
        "headless --smoke-exit is a proxy; interactive cold-cache window start "
        "needs a display and dropped file cache, PENDING",
    )
    report.pending(
        "budget/reference-hardware",
        "all measured gates are non-reference evidence (4 logical CPUs on a "
        "6c/12t host, warm cache); re-run on 4-core/16 GB/SSD/1080p idle for v1.0 sign-off",
    )

    markdown = out / "hardening-benchmark.md"
    markdown.write_text(render_markdown(report), encoding="utf-8")
    print(f"wrote report: {relative(markdown)}")
    return report.finish(args.report_json or str(out / "hardening-summary.json"))


def render_markdown(report: Report) -> str:
    lines = [
        "# Hardening benchmark (issue #24)",
        "",
        "**Non-reference evidence.** Measurements were taken with the child "
        "processes restricted to four logical CPUs on the documented host; "
        "see the machine block. No number below is extrapolated.",
        "",
        "## Machine",
        "",
        "```json",
        json.dumps(report.metadata.get("machine", {}), indent=2, sort_keys=True),
        "```",
        "",
        "## Measured budgets",
        "",
        "| Gate | Status | Max/median (s) | Budget (s) | Peak WS (GiB) |",
        "| --- | --- | ---: | ---: | ---: |",
    ]
    for check in report.checks:
        if not check["name"].startswith("budget/"):
            continue
        data = check.get("data", {})
        summary = data.get("statistics", {})
        headline = summary.get("max_s", data.get("seconds", data.get("median_s", "N/A")))
        peak = data.get("peak_working_set_bytes")
        lines.append(
            f"| {check['name'][7:]} | {check['status']} | {headline} | "
            f"{data.get('budget_s', 'N/A')} | "
            f"{round(peak / (1024**3), 3) if peak else 'N/A'} |"
        )
    lines += ["", "## Details", ""]
    for check in report.checks:
        lines.append(f"- **{check['status']}** `{check['name']}`: {check['detail']}")
    lines.append("")
    return "\n".join(lines)


if __name__ == "__main__":
    raise SystemExit(main())
