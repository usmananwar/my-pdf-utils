# Performance and memory model

This page records how the application is expected to use time and memory, and
what has actually been measured. For the raw numbers and the full issue-budget
ledger see
[`tools/verify/bench_reports/hardening-2026-12-18.md`](../tools/verify/bench_reports/hardening-2026-12-18.md).

No telemetry, perf upload or network call is involved: all evidence is produced
locally by `tools/verify/benchmark.py` and stored in the repository or CI
artifacts.

## Reference class and measurement conditions

The published v1.0 budgets assume a **4-core, 16 GB RAM, SSD, 1080p** machine
running a current supported OS with no concurrent heavy load. Cold-start and
first-page medians assume the OS file cache is dropped or the machine rebooted
between runs; envelope maxima are the absolute maximum of three runs.

The most recent local run was on a 6-core/12-logical-core, 15.9 GiB Windows 11
host with a warm file cache. The hardening harness restricts each measured
child to **4 logical CPUs** via `SetProcessAffinityMask`, so timings are
non-reference evidence only. Do not treat a local PASS as a v1.0 gate PASS.

Heavy measurements live in
[`tools/verify/bench_hardening.py`](../tools/verify/bench_hardening.py) and the
archived report in
[`tools/verify/bench_reports/hardening-2026-12-18.md`](../tools/verify/bench_reports/hardening-2026-12-18.md).
The standard-CI smoke benchmark (`tools/verify/benchmark.py --mode quick`) is
unchanged and deliberately advisory: Ubuntu land CI is already close to its
time budget, so envelope runs must stay local/nightly.

## Memory model

The application is organised so that a document's page data is the dominant
term and the GUI keeps only bounded views of it:

- **Engine / document**: a parsed document holds its object table and page
  tree. Operations work from that model rather than from a duplicated
  in-memory copy of the whole file; peak RSS therefore tracks the document's
  object/text volume and the current operation's working set more closely than
  the raw file size. Exact per-crate retention has not been profiled in this
  pass — see the PENDING memory gates below.
- **Reader / rendering**: each reader tab owns one session. Rendered page
  textures are held in a **bounded texture cache** with eviction of the oldest
  entry; thumbnails are generated in bounded batches. Opening or paging a
  2,000-page document does not allocate one texture per page.
- **Long operations**: work runs on `JobManager` worker threads and streams
  progress events over a bounded channel. The UI polls once per frame and
  never blocks on a worker; cancellation flips an atomic flag immediately.
- **Serialization / conversion**: outputs are written through the runtime's
  atomic writer to a staging path, then published. Buffers are bounded per
  operation rather than per document, so a large merge or conversion does not
  hold every intermediate output in memory at once.
- **Size-based split**: page weights are estimated from each page's own content
  streams plus a conservative per-page allowance. The earlier approach cloned
  and serialised the whole document once per page, so a 500 MB input with a
  large shared stream was effectively quadratic; the measured fix is linear in
  page count. The documented "size mode is approximate" slack has been updated
  to say that large shared objects are excluded from the estimate.
- **PDF/A conversion**: page rasterisation and image compression are prepared
  concurrently (bounded by the available cores, at most four) while objects
  are still numbered sequentially in page order. The output bytes and the
  deterministic trailer `/ID` are unchanged; only the wall-clock time drops.
- **Session state**: only small JSON snapshots (paths, page numbers, view
  settings) are persisted; no page images are stored in the session.

Expected scaling is therefore approximately linear in the working set of the
operation, with an approximately constant GUI overhead. The design target is
peak RSS ≤ 4 GB for viewing/single-document work on a typical 2,000-page file,
and a 4,000-page file opening and paging without OOM on 16 GB. These two gates
are **not yet measured on the reference class** (see the report's ledger); do
not claim them as passed.

## Latency and throughput targets

The full list is in issue #24 and the report ledger. Summary: cold start
≤ 3 s, first page ≤ 2 s, cancel ≤ 1 s / clean termination ≤ 5 s, UI-thread
block ≤ 100 ms during a 500 MB conversion, batch cadence ≤ 1 s, and the
**E-1 through E-10** envelope budgets on generated 500 MB / 2,000-page corpora
(E-8 covers TXT/HTML, E-9 DOCX/XLSX, E-10 PDF/A-2b).

The hardening harness generates 500 MB, 2,000-page, 4,000-page and 100-page
scanned envelopes on demand and reports measured maxima against every budget.
It also times engine open, first-page render and whole-document search through
an ignored release-mode reader test hook, samples child working sets, and
measures a real cooperative CLI batch cancellation. Gates that need an
interactive window, a reference-class machine or a human reviewer stay PENDING
with reasons; no number is fabricated.

## What to run

```sh
cargo build --release --workspace
python tools/verify/bench_hardening.py --out <tmp-dir> \
    --mpdfu target/release/mpdfu.exe --repetitions 3 --timeout 600
# add --full for the 100-page OCR and long batch/cancel measurements; set
# MPDFU_TESSERACT / TESSDATA_PREFIX for the local OCR helper
```

Child processes are pinned to four logical CPUs where the OS permits; the
report records whether that succeeded. Peak working set is sampled from
`GetProcessMemoryInfo` on Windows and from `getrusage` where available. The
standard smoke benchmark remains:

```sh
python tools/verify/benchmark.py --out <tmp-dir> \
    --mpdfu target/release/mpdfu.exe --mode release \
    --repetitions 10 --envelope --envelope-pages 2000 --envelope-mb 500
```

Heavy benchmarks are deliberately kept out of standard CI: the Ubuntu land CI
is already close to its time budget. Benchmarks run as a manual/nightly
artifact, not a standard-CI gate.
