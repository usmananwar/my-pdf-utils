# Accessibility/performance hardening benchmark — issue #24

**Status:** measured on this host, **non-reference evidence**. Every number
below is a real wall-clock or peak-working-set reading from the documented
host; none is extrapolated. All issue #24 envelope budgets measured here PASS,
but reference-hardware sign-off and three interactive/manual gates remain
**PENDING**. This report does not claim WCAG certification, PDF/UA, release
approval, or reference-class conformance.

## Measurement conditions

| Field | Recorded value |
| --- | --- |
| Date | 2026-12-18 |
| Branch | `agent/24-fix` (focused commits for naming/tests, harness, and the three optimisations below) |
| OS | Windows 11, build 10.0.26300 |
| CPU | Intel64 Family 6 Model 158 (i7-8750H-class, 6 physical / 12 logical) |
| CPU restriction | Children pinned to **4 logical CPUs** (`SetProcessAffinityMask`); harness recorded `affinity_applied: true` for every measured child |
| RAM | 15.9 GiB reported by `GlobalMemoryStatusEx` |
| Storage | Host default local SSD; exact model not queried |
| Display | Host display; exactly 1080p not verified |
| Rust / build | 1.88.0, `cargo build --release --workspace`, locked/offline |
| Python | 3.13.5, standard library only |
| Harness | `tools/verify/bench_hardening.py --repetitions 3 --full`; focused reruns `--only reader` / `--only cancel --full` |
| Cache state | OS file cache **not dropped** (no reboot); samples 2–3 of each operation warm, sample 1 not provably cold |
| Load | Host otherwise idle; heavy checks kept out of standard CI (Ubuntu land CI already ~31m40s) |
| Corpus | Generated on demand in a temp dir: 2,000-page, 4,000-page, 500 MB padded (500 pages), 100-page image-only scanned PDF; no large files committed; temp removed after each run |
| Statistic | Envelope budgets use the **maximum of 3 runs**; cold start uses the **median of 10**; search/first-page use the maximum of 3 in-process runs |
| Helper env | `MPDFU_TESSERACT` / `TESSDATA_PREFIX` pointed at the local offline OCR helper; no network |

### Reference-class variance

The reference class is **4 cores / 16 GB / SSD / 1080p / idle**. This host has
12 logical processors and 15.9 GiB RAM; it was CPU-restricted to 4 logical
processors but the file cache was not dropped and 1080p was not verified.
These results are therefore **not** reference-class release evidence; the gate
must be re-run on the documented class before v1.0 sign-off.

## Measured results against every issue budget

E-numbers follow the issue and `docs/performance.md` (E-8 = TXT/HTML,
E-9 = DOCX/XLSX, E-10 = PDF/A-2b). "Max" is the worst of three runs.

| Budget | Limit | Measured (max unless noted) | Result | Evidence |
| --- | ---: | ---: | --- | --- |
| Cold start → headless shell | ≤ 3 s median/10 | 0.1058 s | PASS | `--smoke-exit`, 10 runs; **no interactive window** |
| First page visible (typical doc) | ≤ 2 s median/10 | **PENDING** | PENDING | engine first-page render 0.027951 s max/3 (proxy only); interactive display timing not instrumented |
| Cancel acknowledge | ≤ 1 s max | 0.049 s | PASS | 60-item CLI batch cancel file; first `cancelled` stderr event after 2 s |
| Clean termination after cancel | ≤ 5 s max | 0.052 s | PASS | same run, exit code 8, no partial outputs |
| UI-thread block ≤100 ms during 500 MB conversion | ≤ 100 ms | **PENDING** | PENDING | needs interactive event-loop instrumentation / manual display gate |
| Batch progress/status/log cadence | ≤ 1 s max over ≥60 s | 0.807 s over 82.0 s | PASS | 120 timestamped stderr lines, external wall-clock observation |
| E-1 open + first page, 500 MB | ≤ 10 s | 1.0781 s | PASS | `inspect --json` max/3; peak WS 1.472 GiB |
| E-1 open + first page, 2,000 p | ≤ 10 s | 0.1226 s (engine first page 0.027951 s) | PASS | CLI open max/3 plus in-process render max/3; peak WS 0.014 GiB |
| E-2 whole-document search, 2,000 p | ≤ 5 s | 4.315183 s | PASS | release reader hook, 2,000 hits, max/3 |
| E-3 merge 500 MB + 2,000 p + blank | ≤ 120 s | 2.0389 s | PASS | max/3, peak WS 1.48 GiB |
| E-4 split every-N, 500 MB | ≤ 90 s | 3.6064 s | PASS | `--every 50`, max/3 |
| E-4 split by size, 500 MB | ≤ 90 s | 1.9402 s | PASS | `--target-size 100MB`, max/3 (after fix) |
| E-5 extract 200 p from 2,000 p | ≤ 15 s | 0.0915 s | PASS | `1-200`, max/3 |
| E-6 rotate all + save, 2,000 p | ≤ 30 s | 12.3574 s | PASS | max/3 |
| E-7 OCR 100 scanned pages @300 dpi | ≤ 300 s | 245.4149 s | PASS | local helper, generated image-only PDF, max/3 |
| E-8 convert TXT, 2,000 p | ≤ 60 s | 8.5094 s | PASS | max/3 |
| E-8 convert HTML, 2,000 p | ≤ 60 s | 8.9489 s | PASS | max/3 |
| E-9 convert DOCX, 2,000 p | ≤ 180 s | 8.5318 s | PASS | max/3 |
| E-9 convert XLSX, 2,000 p | ≤ 180 s | 9.2456 s | PASS | max/3 |
| E-10 convert PDF/A-2b, 2,000 p | ≤ 180 s | 70.726 s | PASS | max/3 (after fix) |
| Peak RSS, 2,000 p viewing/ops | ≤ 4 GB | 0.023 GiB peak WS (4,000 p open proxy) | PASS* | Windows `GetProcessMemoryInfo`; see caveat below |
| 4,000 p open/view without OOM on 16 GB | no OOM | 0.1972 s max/3, no OOM | PASS on host | reference-class 16 GB gate still manual |
| Session restore of 10 tabs | ≤ 5 s max/3 (SHOULD) | **PENDING** | PENDING | interactive timing needs a display; GUI model tests cover restore |
| Reference-class re-run | all MUST gates | **PENDING** | PENDING | 4-core/16 GB/SSD/1080p idle machine required |

\* The memory figure is a **peak working set** of the CLI process opening a
4,000-page document, used as a conservative proxy for the 2,000-page viewing
gate. It is not an RSS sample of a long interactive viewing session; the
reference-class memory gate remains a separate sign-off item.

## Optimisations made after a measured miss

1. **Split by size** initially measured **89.23 s max** (median 74.98 s) against
   a 90 s budget — within budget by only 0.77 s, and a likely miss on the
   reference class. Root cause: `page_weight` cloned and serialised the whole
   document once per page, so a large shared stream made the work effectively
   quadratic. The engine now exposes `page_weight_bytes`, which reads only the
   page's own content streams plus a conservative per-page allowance, and
   `mpdfu-pages` uses it. Re-measured max: **1.9402 s**. The documented
   "size mode is approximate" slack was updated; no security/redaction change.
2. **PDF/A-2b conversion** initially measured **210.87 s max** (median
   159.42 s), above the 180 s budget. Page rasterisation and image compression
   are now prepared concurrently (bounded by available cores, at most four),
   with objects still numbered sequentially and the `/ID` seed applied in page
   order for deterministic bytes. Re-measured max: **70.726 s**.
3. **Batch cadence** initially measured a **1.009 s** maximum stderr gap, just
   over the 1 s budget. `CliObserver::tick` now emits progress every 800 ms,
   leaving scheduling headroom. Re-measured max gap on an 82 s batch:
   **0.807 s**.

No redaction, signing, offline, telemetry or data-safety guarantee was weakened.
The performance work touched only the page-split weight path, PDF/A page
preparation and CLI progress cadence.

## Honest pending gates

- Physical keyboard-only walkthrough, OS screen-reader pass and high-contrast /
  100–200% visual review are recorded in the accessibility audit, not claimed.
- Interactive first-page visibility and UI-thread stall need a display and
  event-loop instrumentation; engine proxies are reported separately.
- 10-tab interactive session restore needs a display.
- Reference-class hardware re-run with dropped file cache is required for v1.0.

## Reproduce

```sh
cargo build --release --workspace
python tools/verify/bench_hardening.py --out <TMP> \
  --mpdfu target/release/mpdfu.exe --repetitions 3 --full
# focused reruns: --only reader / --only cancel --full
```

All generated corpora live in a temporary directory and are removed on exit;
raw JSON/Markdown from each run is written only to the caller's output
directory and is not committed (it contains machine-specific temp paths).
