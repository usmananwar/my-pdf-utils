# Accessibility/performance hardening benchmark — issue #24

**Status:** measured on this host, **non-reference evidence**. Every number
below is a real wall-clock, peak-working-set or word-recall reading from the
documented host; none is extrapolated. All measured issue #24 budgets PASS here,
but reference-hardware sign-off and the interactive/manual gates remain
**PENDING**. This report does not claim WCAG certification, PDF/UA, release
approval or reference-class conformance.

Two runs are combined: a full run
(`bench24b`, `--repetitions 3 --full`) for the envelope, OCR, cancel and
instrumentation gates, and a focused instrumentation rerun (`bench24c`,
`--only instrumentation`) after correcting the peak-working-set binary
selection. The focused rerun is marked where it supplies the reported number.

## Measurement conditions

| Field | Recorded value |
| --- | --- |
| Date | 2026-12-18 |
| Branch | `agent/24-fix2` (focused commits for a11y, harness methodology, OCR optimisation and docs) |
| OS | Windows 11, build 10.0.26300 |
| CPU | Intel64 Family 6 Model 158 (i7-8750H-class, 6 physical / 12 logical) |
| CPU restriction | Children pinned to **4 logical CPUs** (`SetProcessAffinityMask`); `affinity_applied: true` for every measured child |
| RAM | 15.9 GiB reported by `GlobalMemoryStatusEx` |
| Storage | Host default local SSD; exact model not queried |
| Display | Host display; exactly 1080p not verified |
| Rust / build | 1.88.0, `cargo build --release --workspace --locked --offline`, plus `cargo test --release --no-run` for ignored hooks |
| Python | 3.13.5; Pillow only for the on-demand OCR corpus |
| Harness | `tools/verify/bench_hardening.py --repetitions 3 --timeout 900 --full`; focused `--only instrumentation` rerun |
| Cache state | OS file cache **not dropped** (no reboot); sample 1 is not provably cold |
| Load | Host otherwise idle for the final run; heavy checks kept out of standard CI (Ubuntu land CI ~24m23s) |
| Corpus | Generated on demand in a temp dir: 2,000-page, 4,000-page, 500 MB padded, content-heavy 2,000-page split fixture, and 100 realistically rendered 300 dpi English scan pages; no large files committed; temp removed after each run |
| Statistic | Envelope budgets use the **maximum of 3 runs**; cold start the **median of 10**; engine hooks the maximum of 3 in-process runs |
| Helper env | `MPDFU_TESSERACT` / `TESSDATA_PREFIX` pointed at the local offline OCR helper; no network |

### Reference-class variance

The reference class is **4 cores / 16 GB / SSD / 1080p / idle**. This host has
12 logical processors and 15.9 GiB RAM; it was restricted to 4 logical CPUs but
the file cache was not dropped and 1080p was not verified. These results are
therefore **not** reference-class release evidence; the gate must be re-run on
the documented class before v1.0 sign-off.

## Measured results against every issue budget

E-numbers follow the issue and `docs/performance.md` (E-8 = TXT/HTML,
E-9 = DOCX/XLSX, E-10 = PDF/A-2b). "Max" is the worst of three runs.

| Budget | Limit | Measured (max unless noted) | Result | Evidence |
| --- | ---: | ---: | --- | --- |
| Cold start → headless shell | ≤ 3 s median/10 | 0.0877 s | PASS | `--smoke-exit`, 10 runs; **no interactive window** |
| First page visible (typical doc), interactive | ≤ 2 s median/10 | **PENDING** | PENDING | engine first-page render 0.030405 s max/3 and E-1 sums below; interactive display timing needs a display |
| Cancel acknowledge | ≤ 1 s max | 0.038 s | PASS | 60-item CLI batch cancel; first `cancelled` event after cancel file |
| Clean termination after cancel | ≤ 5 s max | 0.042 s | PASS | same run, exit code 8 |
| Cancel integrity | no partial/corrupt/temp, input intact | no leftovers, no corrupt outputs, input hash unchanged, prior outputs kept | PASS | hashed source and every output before/after cancel |
| UI-thread stall during 500 MB conversion | ≤ 100 ms | 0.063 ms max poll / 5.065 ms max frame | PASS | headless egui + `JobManager` frames during a real conversion (843,295 frames, focused rerun); display composition still PENDING |
| Batch progress/status/log cadence | ≤ 1 s max over ≥60 s | 0.807 s over 88.2 s | PASS | 128 timestamped stderr lines |
| E-1 open + first page, 500 MB | ≤ 10 s | **1.102917 s** (open 0.457037 s + first page 0.645880 s) | PASS | sum of both components in one timed section, 3 fresh opens, release engine hook |
| E-1 open + first page, 2,000 p | ≤ 10 s | **0.110682 s** (open 0.061165 s + first page 0.049518 s) | PASS | same combined hook |
| E-2 whole-document search, 2,000 p | ≤ 5 s | 4.969234 s | PASS | release reader hook, max/3, 2,000 hits; **tight margin (0.031 s)** |
| E-3 merge 500 MB + 2,000 p + blank | ≤ 120 s | 1.2105 s | PASS | max/3, peak WS 1.481 GiB |
| E-4 split every-N, 500 MB | ≤ 90 s | 3.3061 s | PASS | `--every 50`, max/3 |
| E-4 split by size, content-heavy 2,000 p | ≤ 90 s | 3.6461 s | PASS | `--target-size 4MB`, max/3; **10 parts covering 2,000/2,000 pages**, part sizes 4,015,185…700,478 bytes (see below) |
| E-5 extract 200 p from 2,000 p | ≤ 15 s | 0.1398 s | PASS | `1-200`, max/3 |
| E-6 rotate all + save, 2,000 p | ≤ 30 s | 11.6977 s | PASS | max/3 |
| E-7 OCR 100 scanned pages @300 dpi | ≤ 300 s | 220.1775 s (median 217.4525 s) | PASS | realistic text-density 2550×3300 pages, local helper, max/3; peak WS 0.472 GiB |
| E-7 OCR word recall | ≥ 0.95 | 0.9999 (17,598/17,600) | PASS | word-level ground truth, searchable TXT layer extracted and compared |
| E-8 convert TXT, 2,000 p | ≤ 60 s | 9.0412 s | PASS | max/3 |
| E-8 convert HTML, 2,000 p | ≤ 60 s | 8.8303 s | PASS | max/3 |
| E-9 convert DOCX, 2,000 p | ≤ 180 s | 9.253 s | PASS | max/3 |
| E-9 convert XLSX, 2,000 p | ≤ 180 s | 10.8332 s | PASS | max/3 |
| E-10 convert PDF/A-2b, 2,000 p | ≤ 180 s | 78.4371 s | PASS | max/3 |
| Peak RSS, 2,000 p reader session | ≤ 4 GB | 0.048 GiB peak WS | PASS | headless reader session: page 1 + 24 thumbnails, direct release test-binary measurement (focused rerun) |
| Peak RSS proxy, 4,000 p CLI open | ≤ 4 GB | 0.023 GiB peak WS | PASS | Windows `GetProcessMemoryInfo`; proxy, not an interactive viewing sample |
| 4,000 p open without OOM on 16 GB | no OOM | 0.1209 s max/3, no OOM | PASS on host | reference-class 16 GB gate still manual |
| Session restore, 10 tabs | ≤ 5 s max/3 (SHOULD) | 0.045867 s | PASS | headless shell model restore, 10 tabs validated (focused rerun); interactive painting PENDING |
| Reference-class re-run | all MUST gates | **PENDING** | PENDING | 4-core/16 GB/SSD/1080p idle machine required |

\* Part sizes for E-4 by size: nine parts of ~4.02 MB and one final part of
700,478 bytes; the page split is `[218, 218, 218, 218, 218, 218, 218, 218,
218, 38]`. This replaces the earlier weak fixture where a 100 MB target on the
500 MB padded file produced a single part and measured only weight estimation.

## Methodology corrections in this pass

1. **E-1 is now a sum.** An ignored `mpdfu-reader` hook opens a fresh document
   and renders page 1 at 150 dpi inside one `Instant`, three times, printing
   open/first-page components and the worst combined sum. Both large fixtures
   are measured; interactive first-page visibility stays a separate display
   gate.
2. **E-4 by size materialises real parts.** A 2,000-page content-heavy fixture
   (~18 KB drawing stream per page) with a 4 MB target yields 10 parts. The
   harness counts files, verifies every part parses and that all 2,000 pages
   are covered, and records part sizes.
3. **E-7 uses a realistic corpus.** 100 pages of clean English text rendered at
   2550×3300 (letter, 300 dpi) from a system font, with per-page word ground
   truth generated on demand; no third-party documents or committed assets.
   The searchable output is extracted to TXT and scored by multiset word recall
   against the ≥0.95 release gate.
4. **Headless instrumentation.** UI-stall times `JobManager::poll` and egui
   frames while a real 500 MB conversion runs on a worker; session RSS samples
   the peak working set of the release GUI test binary rendering page 1 and 24
   thumbnails; 10-tab restore times the real `open_files` path; cancel integrity
   hashes inputs and outputs before and after a real cancel.

## Optimisations made after a measured miss

1. **OCR recognition is now bounded-parallel** (at most four workers, one
   helper thread each). The first realistic run measured **671.42 s** max against
   the 300 s budget. Recognition (render + helper invocation) is per-page and
   independent; it now runs on a bounded pool with the caller's cancel flag
   polled by the main thread, while document mutation stays sequential in page
   order. Re-measured max: **220.1775 s**, with byte-identical output across
   repeated runs and recall unchanged at 0.9999. No accuracy limit or language
   policy was weakened.
2. **Split by size** previously cloned/serialised the whole document per page;
   `page_weight_bytes` reads only the page's own content streams (already in
   the landed baseline). The weak single-part fixture was replaced as above.
3. **PDF/A-2b** page preparation runs concurrently (bounded to four) with
   sequential object numbering and a deterministic `/ID` (landed baseline).
4. **Batch cadence** emits progress every 800 ms (landed baseline), measured
   0.807 s max here.

No redaction, signing, offline, telemetry or data-safety guarantee was weakened.

## Honest pending gates

- Physical keyboard-only walkthrough, OS screen-reader pass, and high-contrast /
  100–200% visual review are recorded in the accessibility audit, not claimed.
- Interactive first-page visibility, interactive cold-cache window start, and
  display composition during a 500 MB conversion need a display and remain
  PENDING; headless engine/frame measurements are reported separately.
- 10-tab interactive painting after restore needs a display; the model restore
  is measured headlessly.
- Reference-class hardware re-run with dropped file cache is required for v1.0.

## Reproduce

```sh
cargo build --release --workspace
cargo test --release --workspace --no-run
python tools/verify/bench_hardening.py --out <TMP> \
  --mpdfu target/release/mpdfu.exe --repetitions 3 --timeout 900 --full
# focused instrumentation rerun: --only instrumentation
```

All generated corpora live in a temporary directory and are removed on exit;
raw JSON/Markdown from each run is written only to the caller's output
directory and is not committed (it contains machine-specific temp paths).
