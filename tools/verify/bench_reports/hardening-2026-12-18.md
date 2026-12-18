# Performance hardening benchmark report — issue #24

**Status:** partial evidence. The measured operations below are real, repeatable
measurements on the local Windows host. The v1.0 reference-class gates that
need a 4-core idle machine, an interactive window, large generated corpora, or
OS memory instrumentation are **PENDING manual/reference verification** and are
not claimed as passed. No numbers in this report were fabricated or extrapolated.

## Measurement conditions

| Field | Recorded value |
| --- | --- |
| Date | 2026-12-18 |
| Commit / branch | `agent/24` (this report's commit) |
| OS | Windows 11 Home, build 10.0.26300 |
| CPU | Intel Core i7-8750H @ 2.20 GHz, 12 logical processors |
| RAM | 15.9 GiB reported by `GlobalMemoryStatusEx` |
| Storage | Local SSD (host default); exact model not queried |
| Display | Host display; not verified as exactly 1080p |
| Python | 3.13.5 (standard library only) |
| Rust / build | 1.88.0, `cargo build --release --workspace` |
| Binary | `target/release/mpdfu.exe` (CLI) and `my-pdf-utils.exe` (GUI smoke) |
| Harness | `tools/verify/benchmark.py --mode release --repetitions 3 --envelope --envelope-pages 200` |
| Cache state | Sample 1 is a fresh process; samples 2–3 are warm. OS file cache was **not** dropped and CPU caches were not flushed — no reboot was possible. |
| Load | Host was otherwise idle during the run; no other heavy jobs were active. |
| Repetitions / statistic | 3 per operation; median is the headline, min/mean/max/stdev in the JSON. |
| Corpus | Generated on demand by `tools/verify/fixtures.py`: an 8-page typical PDF and a 200-page envelope PDF (no large files committed). |

### Reference-class variance

The issue defines the reference class as **4 CPU cores, 16 GB RAM, SSD,
1080p, current supported OS, idle**. This host has 12 logical processors (6
physical cores) and 15.9 GiB RAM. It is **not** the reference class, and the
file cache was not dropped. These timings therefore show that the measured
paths are fast and non-regressing, but they are **not** reference-class release
evidence and must be re-run on the documented class before v1.0 sign-off.

## Measured operations (real numbers)

| Operation | Samples | Median | Mean | Max | Budget | Result |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `cold-version` (`--version`) | 3 | 0.0113 s | 0.0114 s | 0.0122 s | 1.0 s (harness smoke) | PASS |
| `cold-help` (`--help`) | 3 | 0.0114 s | 0.0116 s | 0.0123 s | 1.0 s (harness smoke) | PASS |
| `inspect-typical` (8 p) | 3 | 0.0116 s | 0.0123 s | 0.0146 s | 1.0 s (harness smoke) | PASS |
| `merge-typical` (8 p) | 3 | 0.0160 s | 0.0161 s | 0.0172 s | 3.0 s (harness smoke) | PASS |
| `split-typical` (8 p) | 3 | 0.0282 s | 0.0277 s | 0.0284 s | 3.0 s (harness smoke) | PASS |
| `extract-typical` (8 p) | 3 | 0.0165 s | 0.0162 s | 0.0174 s | 3.0 s (harness smoke) | PASS |
| `rotate-typical` (8 p) | 3 | 0.0188 s | 0.0186 s | 0.0190 s | 3.0 s (harness smoke) | PASS |
| `convert-txt-typical` (8 p) | 3 | 0.0170 s | 0.0164 s | 0.0175 s | none (informational) | PASS (exit only) |
| `gui-smoke-exit` | 3 | 0.0791 s | 0.0792 s | 0.0796 s | 5.0 s (harness smoke) | PASS |
| `inspect-envelope` (200 p) | 3 | 0.0155 s | 0.0164 s | 0.0184 s | 30.0 s (harness smoke) | PASS |

The harness budgets above are its existing smoke budgets, **not** the v1.0
issue budgets. They are recorded so a regression is visible; passing them is
not evidence of conformance to an issue budget.

Raw JSON and a generated Markdown table are in the run output directory
(`benchmark-summary.json`, `benchmark-report.md`). This report is the committed
archive; the temp run directory is not.

## Issue #24 budget ledger

Every budget from the issue is listed. "Measured" only refers to a real number
above; the rest are honestly marked pending.

| # | Issue budget | Result here | Evidence / blocker |
| --- | --- | --- | --- |
| Start | Cold start to interactive main window ≤3 s, median 10, cache dropped | **PENDING** | `--smoke-exit` headless startup measured (0.079 s), but it does not open an interactive window. No display automation on this host. |
| First page | First page visible ≤2 s, median 10 opens | **PENDING** | Reader rendering + texture cache exist; no in-process first-page timer. |
| Cancel | Acknowledge ≤1 s and clean termination ≤5 s, every run | **PENDING** | `JobManager` cooperative cancel and timestamped `Cancelled` event are covered by GUI tests; not timed on a 500 MB job. |
| UI stall | No UI-thread block >100 ms during 500 MB conversion | **PENDING** | Needs interactive event-loop instrumentation. |
| Batch | Progress/status/log flush ≤1 s max over ≥60 s batch | **PENDING** | Engine/CLI tests cover per-item status; stderr/`--json` flush timing not instrumented. |
| E-1 | Open + first page ≤10 s on 500 MB and 2,000 p | **PENDING** | `inspect` on a 200 p generated envelope was 0.016 s (median); no 500 MB / 2,000 p corpus and no first-page timer. |
| E-2 | Whole-document search ≤5 s on 2,000 p | **PENDING** | Search is in the reader/engine, not the CLI; no in-process harness. |
| E-3 | Merge ≤120 s on 500 MB + 2,000 p | **PENDING** | 8-page merge measured; envelope merge not run. |
| E-4 | Split (every-N / by-size) ≤90 s on 500 MB | **PENDING** | 8-page split measured; envelope split not run. |
| E-5 | Extract 200 p ≤15 s on 2,000 p | **PENDING** | 8-page extract measured; 2,000 p corpus not generated. |
| E-6 | Rotate all + save ≤30 s on 2,000 p | **PENDING** | 8-page rotate measured; 2,000 p corpus not generated. |
| E-7 | OCR 100 scanned pages, 300 dpi, ≤300 s | **PENDING** | Local helper is available but no 100-page scanned corpus; not run. |
| E-8 | Convert TXT/HTML ≤60 s, DOCX/XLSX ≤180 s, PDF/A-2b ≤180 s on 2,000 p | **PENDING** | 8-page TXT convert measured (informational, 0.017 s); 2,000 p gates not run. |
| RSS | Peak RSS ≤4 GB on 2,000 p typical | **PENDING** | `getrusage` peak RSS is unavailable on Windows; no number fabricated. |
| RSS | 4,000 p opens/views without OOM on 16 GB | **PENDING** | Not run; no 4,000 p corpus. |
| Restore | 10 tabs ≤5 s (SHOULD) | **PENDING** | Session persistence/restore is implemented and GUI-tested; not timed. |

## Optimisations in this pass

No engine/domain hot path was changed in this pass. The audit found the
measurable CLI paths already well inside the harness smoke budgets, so changing
serialisation/copy loops without envelope evidence would be speculation that
could weaken redaction, signing, or offline guarantees. The performance work
is therefore: a repeatable, honest harness (corrected pending reasons, an
informational real conversion measurement), this evidence archive, and the
memory model in `docs/performance.md`. Any envelope miss will be fixed with a
targeted change once a 500 MB / 2,000 p corpus is available on the reference
class.

## Reproduction

```sh
cargo build --release --workspace
python tools/verify/benchmark.py --out <tmp-dir> \
    --mpdfu target/release/mpdfu.exe --mode release \
    --repetitions 10 --envelope --envelope-pages 2000 --envelope-mb 500
```

For reference-class sign-off, run on a 4-core/16 GB/SSD/1080p idle machine,
drop the file cache (or reboot) before the first cold-start sample, and use
`--repetitions 10` for the median budgets. The interactive-window, cancel, UI
stall, batch cadence, session-restore, search and memory gates need separate
instrumentation described in `docs/verification.md`.
