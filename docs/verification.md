# Verification toolkit

This document describes the shared, reusable verification harnesses in
`tools/verify/`, how they fit into CI, and which checks are automated versus
manual. Feature issues own their own unit and integration tests; this toolkit
owns corpus generation, cross-cutting contract/security/performance checks,
and release-quality documentation.

Everything here is generated locally from original fixtures. No third-party
documents or externally sourced sample files are committed, and no harness
requires a network connection at runtime.

## Quick start

Build once, then run the single entry point:

```sh
cargo build --workspace --locked
python tools/verify/verify_all.py --out <OUTPUT_DIR> --fast
```

`--fast` skips nested `cargo test` invocations because the standard CI test
job already runs them. Drop `--fast` for a full local pass. Add `--envelope`
to include the on-demand large-document benchmark.

Individual harnesses (all take repository-relative or caller-supplied paths;
none write into the repository):

```sh
python tools/verify/fixtures.py build --out <OUTPUT_DIR>
python tools/verify/fixtures.py check --out <OUTPUT_DIR>
python tools/verify/offline_audit.py --self-test
python tools/verify/contract_suite.py --mpdfu target/debug/mpdfu
python tools/verify/equivalence_suite.py
python tools/verify/security_suite.py --mpdfu target/debug/mpdfu --skip-cargo
python tools/verify/benchmark.py --out <OUTPUT_DIR> --mode quick
python tools/verify/accessibility.py --skip-cargo
python tools/verify/sbom_audit.py --out <OUTPUT_DIR> --self-test
python tools/verify/docs_links.py
python tools/verify/ocr/word_recall.py --out <OCR_OUTPUT_DIR>
```

Most scripts print a structured `N pass, M fail, K pending` summary (benchmark
quick mode adds an `advisory` count), can write a JSON report with
`--report-json`, and exit non-zero **only** on real failures. A `PENDING` line
always carries a reason; absent features are never silently skipped and are
never reported as passes. Quick-mode benchmark numbers are `ADVISORY`, never
release PASS results.

On Windows, substitute `target\debug\mpdfu.exe` for the binary path. The
scripts auto-detect the correct default binary name.

## Harness inventory

| Script | Purpose |
| --- | --- |
| `verify_common.py` | Shared helpers: CLI runner with timeouts, PASS/FAIL/PENDING report accumulator, dependency-free JSON Schema validator, repo-relative paths |
| `fixtures.py` | Deterministic fixture/corpus builders, hash manifest, rebuild check, cleanup |
| `offline_audit.py` | Static network/update import and direct-dependency audit, transitive lockfile context, optional egress-blocked runtime, injection self-test |
| `contract_suite.py` | Dynamically derived grammar/help snapshot, JSON schema validation, exit-code matrix, password precedence, safety flags |
| `equivalence_suite.py` | Runs the in-repo controller-vs-CLI equivalence tests, verifies test discovery, reports per-operation PASS and explicit coverage gaps |
| `security_suite.py` | Malformed-input fuzz runner, fault-injection aggregation, secret sentinel sweep, redaction deep scan, signature matrix helper |
| `benchmark.py` | Machine/OS/cache/corpus/repetitions/statistics, advisory quick mode vs release budgets, PENDING for unmeasurable operations |
| `accessibility.py` | String-bundle lint, bundle structure, GUI theme tests, manual audit template check |
| `sbom_audit.py` | Deterministic SPDX-style inventory, license policy against `deny.toml`, notices, reproducibility, injection self-test |
| `docs_links.py` | Relative Markdown link check |
| `ocr/word_recall.py` | 50-page clean English 300 dpi corpus, word-recall gate (>=95%) and failing self-test |
| `verify_all.py` | Aggregate runner for the quick toolchain |

## Fixture corpus

`fixtures.py build --out DIR` writes all artifacts into `DIR` and a
`manifest.json` listing each artifact's path, category, byte size, SHA-256,
regeneration command and note. `fixtures.py check --out DIR` rebuilds into a
temporary directory and compares every hash; `fixtures.py clean --out DIR`
removes the generated files. The generator seed is fixed, so a clean checkout
reproduces identical bytes. Large artifacts are generated on demand and are
never committed.

| Category | Generated now | Notes |
| --- | --- | --- |
| `core` | yes | basic and multi-page; PDF versions 1.4/1.5/1.7/2.0; letter/A4/custom geometry; rotation; outlines; annotations; forms; structural dummy signature objects (no key material; the second has an inconsistent `/ByteRange`); image-only scans; tagged; attachment; RC4-encrypted sample (reusing `tools/fixtures/generate_fixtures.py`). Cryptographic signature verification is PENDING. |
| `malformed` | yes | 120 deterministic truncated/mutated files by default (count is a parameter) |
| `images` | yes | PNG, BMP and PPM generated with `zlib`/`struct` only |
| `containers` | yes | ePub (stored `mimetype` + OCF container), CBZ (stored ZIP of images), and CBR (deterministic stored-mode RAR4 and RAR5 archives with generated image pages) |
| `conversion` | inputs only | TXT/HTML/RTF inputs plus a `conversion-outputs-pending.json`; output truth belongs to the conversion feature suite |
| `ocr` | yes | 5x7 bitmap-font rendered images with word-level bounding boxes in `ocr-truth.json` |
| `compare` | yes | a pair with planted text, annotation and metadata differences plus `compare-manifest.json` |
| `envelope` | on demand | `--envelope-pages` up to 2000 and `--envelope-mb` up to 500; streamed to disk, not committed |

A few mutants in the malformed corpus remain structurally readable after
mutation; the fuzz harness records the full exit-code distribution rather than
pretending every mutant fails. The requirement it enforces is a typed outcome,
zero panic markers and zero timeouts.

## CI quality matrix

The standard workflow (`.github/workflows/ci.yml`) runs on Windows x64, macOS
and Linux x86_64 with least-privilege `contents: read` permissions. Each
platform runs format, clippy with `-D warnings`, cargo-deny, tests, build, CLI
and GUI smokes, followed by the fast quality harnesses: fixture build plus
determinism check, offline source audit, CLI contract suite, equivalence suite,
security suite (with nested cargo tests skipped, since the main test step
covers them), quick benchmark, accessibility lint and SBOM/license audit. Linux
additionally runs the offline runtime audit: it probes `unshare -n` and
`sudo -n unshare -n`, asserts a connection attempt is blocked, and runs the
test suite inside that namespace; if namespace privileges are unavailable the
step reports PENDING instead of failing. Its scale is a smoke run, not a
release measurement. **CI-budget residual for QA:** the Ubuntu land job has
been observed near or above the 30-minute budget. This pass therefore added no
new heavy CI step: the per-screen accessibility assertions are ordinary unit
tests inside the existing GUI test job, and all envelope/benchmark evidence is
produced manually or by the advisory nightly workflow. Track the Ubuntu job
duration against the budget separately; do not add benchmark or screen-reader
work to the standard matrix.

The nightly/extended workflow (`.github/workflows/ci-extended.yml`) runs a
larger malformed corpus with a 60-second per-file bound, the envelope benchmark
on demand, and the offline runtime suite. Its documented budget is 60 minutes;
it is advisory and never blocks the standard merge gate. **GitHub only
schedules `schedule` and exposes `workflow_dispatch` for a workflow file on the
default branch.** While this file lives on an integration branch the nightly
trigger is inert and these checks must be run manually; after promotion to the
default branch cron and dispatch become active without edits.

X11 and Wayland smoke tests are documented as manual platform gates. The
automated GUI smoke uses the headless `--smoke-exit` path so it does not
depend on a display server; adding a real-window smoke is optional and
non-blocking because display servers are unreliable on hosted runners.

## Contract coverage

The contract suite discovers implemented verbs from `crates/mpdfu-cli/cli-grammar.json`
at run time, so a newly implemented feature is picked up automatically and an
absent one is reported PENDING. Current coverage:

- grammar snapshot: the verb/flag lists are derived from the committed grammar
  and compared to live `--help` in both directions; counts and specific verb
  names are never hard-coded, so additive verbs/flags pass. Implemented flags
  are probed against the binary's JSON error category; the fixed exit-code
  vocabulary 0-9 is the only required constant;
- help snapshot: root help plus one help page per verb, derived from grammar;
- JSON schemas: envelope and inspect results validated with a stdlib
  validator, including a validator self-test that rejects a mutated envelope;
- real exit codes 0, 2, 3, 4, 5 and 6 (success, usage, missing input,
  password, unsupported input, output collision);
- password precedence (flag over environment over stdin), non-interactive
  closed-stdin behaviour, and absence of secret material in stdout/stderr;
- dry-run writes nothing, deterministic naming, `--yes` does not bypass a
  collision, `--overwrite` replaces atomically.

Exit code 1 (verification-negative), 7 (batch partial failure), 8 (cancel)
and 9 (internal error) are exercised by the Rust dispatch contract tests with
injected handlers. The black-box suite reports them PENDING until the
corresponding real verbs exist.

`equivalence_suite.py` runs the real in-repo controller/model-vs-CLI tests:
`gui_controller_and_cli_produce_equivalent_documents` and
`screen_controller_matches_cli_dispatch` (page tools),
`gui_controller_and_cli_produce_identical_outputs` (forms),
`gui_form_and_cli_dispatch_produce_equivalent_documents` (insert tools) and
`cli_and_screen_contexts_agree_on_global_options` (global options). It
discovers tests with `cargo test -- --list`, fails if a required test is
missing or fails, and reports PASS per implemented verb that shares the tested
controller family. This is **controller/model equivalence plus byte-level
output equality, not full OS GUI automation**: a representative operation is
exercised per family and the exact evidence test is named in each result.
Verbs without a dedicated test are listed in `equivalence/coverage-gaps` and
reported PENDING, not claimed as fully verified. Full OS-level GUI automation
remains a manual future gate.

## Offline and privacy

`offline_audit.py` scans Rust sources for socket/network/HTTP/TLS/telemetry/
update APIs and scans *direct* dependencies declared in manifests. Identifiers
such as a hyperlink colour constant do not false-positive because patterns are
word-boundary matched. The lockfile is scanned by **package name** (not by
source API token): network-capable crate names such as `tokio` are reported
informationally with their versions, a reverse-dependency path back to the
workspace root and a scope note (for this build `tokio` is a WASM-only
transitive GUI dependency via `wasm-bindgen-futures`). These entries are not
direct declarations, are not product-originated source, and remain covered by
`cargo deny check`; they never fail the direct-dependency audit. A
per-file/per-token allowlist with a written reason is supported at
`tools/verify/offline_allowlist.json` (empty by default). `--self-test` injects
a forbidden import and dependency into a temporary crate tree and must fail.

`--runtime` re-runs the test suite with `--offline`. On Linux it probes
`unshare -n` and `sudo -n unshare -n` with a connection attempt: a blocked
probe proves the namespace has no egress, and the suite runs in the same
wrapper. If namespace privileges are unavailable, the script reports PENDING
for the hard guarantee and still runs with dead-end proxy variables. A
packet-capture assertion of "zero product-originated connections" remains a
manual platform gate, not a claimed automated result. The link-click path
(handing external URLs to the OS browser only after an explicit user click,
not opening them in-process) is implemented by the Reader; automated GUI
click-through coverage remains PENDING and is a manual platform check.

## Security and reliability

- **Fuzz:** 120+ generated malformed PDFs through `mpdfu inspect`; requires a
  typed exit outcome, no panic marker and a per-file time bound (5 s quick,
  60 s extended).
- **Fault injection and temp cleanup:** the harness aggregates
  `cargo test -p mpdfu-runtime` and `-p mpdfu-engine`, which own atomic-write
  and temp-cleanup guarantees. Disk-full, permission-denied, rename-failure
  and kill-mid-operation injection are not portable through a stdlib script
  and are reported PENDING with a pointer to the runtime safety tests.
- **Secret sentinel sweep:** verifies fixture password material never reaches
  stdout/stderr, and scans an optional output directory for raw sentinel
  bytes. A positive/negative scanner self-test is built in.
- **Redaction deep scan:** scans raw bytes, Flate-decompressed streams and
  content-stream text of synthetic positive/negative fixtures. Pass
  `--redacted-dir` once feature #12 emits output to scan it; until then that
  check is PENDING.
- **Signature matrix:** parameterized with `--verify-command` and
  intentionally PENDING until the `verify` verb exists. When it lands, the
  intended expectations are valid -> 0, invalid -> 1, unsigned -> 1.

## Benchmarks

`benchmark.py` records platform/OS/CPU/RAM, cache state, corpus description,
repetitions and min/median/mean/max/stdev per operation. It measures cold CLI
startup (`--version`, `--help`), GUI headless startup, and inspect/merge/split/
extract/rotate on a generated typical document, plus an informational small
TXT conversion (not a 2000-page conversion gate). With `--envelope` it also
measures inspect on an on-demand document of up to 2000 pages / 500 MB. Peak
resident memory is reported where a standard-library child-process RSS API is
available (Unix `getrusage`), otherwise `N/A` — never a guessed number.

`bench_hardening.py` is the issue #24 envelope harness. It generates 500 MB,
2,000-page, 4,000-page and 100-page scanned PDFs on demand, restricts children
to four logical CPUs where the OS permits, records the machine/cache state, and
measures the E-1…E-10 budgets, engine open/first-page/search, cold headless
start, memory working sets and real batch cancellation. An archived, honest run
against the issue #24 budget ledger is in
[`tools/verify/bench_reports/hardening-2026-12-18.md`](../tools/verify/bench_reports/hardening-2026-12-18.md).
It records the actual host (not the reference class), corpus, repetitions,
measured numbers, and every issue budget as PASS/FAIL/PENDING with a reason.

Reference-class machine for the published budgets: **4 cores, 16 GB RAM, SSD,
1080p**. Quick mode (CI) is labelled `ADVISORY`: it uses relaxed 120 s budgets
purely to catch launch/hang failures, records `advisory_within_budget`, and its
numbers are explicitly **not** release results and never count as release
PASS. Release mode uses the documented per-operation budgets with real
`within_budget` gating and is meant to be run manually on the reference class.
The Markdown report has an explicit Status column and advisory annotations, and
is written to `<OUTPUT_DIR>/benchmark-report.md`, with structured data in
`<OUTPUT_DIR>/benchmark-summary.json`.

Gates needing a display, the reference-class machine or a human remain
explicitly PENDING, never fabricated: interactive first-page visibility,
interactive cold-cache window start, display composition during a 500 MB
conversion, high-contrast/scaling visual review and reference-hardware
sign-off. The harness now measures the headless counterparts: E-1 sums
open + first-page render for the 500 MB and 2,000-page fixtures, E-4 runs a
full multi-part by-size split of a content-heavy 2,000-page fixture, E-7 uses
100 realistically rendered 300 dpi English pages with word-level ground truth,
headless UI poll/frame stall is timed during a real 500 MB conversion, a
headless 2,000-page reader session is timed and its peak working set sampled,
10-tab model restore is timed, and cancel integrity (no partial outputs, inputs
untouched, completed outputs kept) is asserted. These are diagnostic/headless
evidence, not interactive or reference-class sign-off.

## Accessibility

`accessibility.py` runs the GUI string-bundle lint, checks that the i18n bundle
parses and has no empty values, and runs the GUI crate tests. Those tests now
include headless AccessKit tree/keyboard assertions for representative controls
on every registered screen, the shell menu/navigation/tabs, command palette,
file picker and modal dialogs, plus a cross-screen floor requiring a named
interactive control per screen (`crates/mpdfu-gui/src/a11y.rs`,
`crates/mpdfu-gui/src/app/a11y_tests.rs` and `crates/mpdfu-gui/src/screens/`).
They are not an assertion of every widget; the dialog default focus and status
text exposure are asserted explicitly, while egui 0.32 exposes no selected or
expanded property. Automated results are reported as PASS/FAIL.

The archived audit is
[`tools/verify/accessibility-audit-2026-12-18.md`](../tools/verify/accessibility-audit-2026-12-18.md):
a screen inventory, findings/fixes, automated evidence and the remaining
manual gates. Keyboard-only, screen-reader and high-contrast reviews still
require a human and real hardware. Use the template at
`tools/verify/templates/manual-accessibility-audit.md` and attach the filled
report to the release record. The orchestration toolkit itself does not modify
GUI product code; the accessibility fixes live in the GUI crate.

## SBOM, notices and licenses

`sbom_audit.py` runs `cargo metadata --format-version 1 --locked --offline`
and writes a deterministic SPDX-style inventory to a caller-supplied path.
The `created` field is fixed intentionally so regeneration is byte-for-byte
reproducible. Packages are classified as workspace/direct/transitive, and every
declared license is checked against the allow list in `deny.toml`, including
the one documented helper-font exception. `MIT/Apache-2.0` style aliases,
`OR`/`AND` expressions and `WITH` exceptions are handled. Disallowed, unknown
or missing licenses fail the audit. `--self-test` injects bad entries and must
reject them.

Notices completeness checks both license files and every workspace package's
declared license. Distributed package contents (both notice files, generated
third-party notices, OCR helper/data, SBOM and offline docs) are verified by
`tools/release/audit_package.py` in every release build; see
[release.md](release.md) and [packaging/README.md](../packaging/README.md).
`cargo deny check` in CI remains the authoritative advisory/ban/source gate.

## Feature issue → verification map

The black-box harnesses discover features at run time from CLI grammar and
capability probes, so a feature that lands is checked without editing these
scripts. The table records where each public feature area is covered or where
a harness hook is waiting.

| Issue | Area | Verification |
| --- | --- | --- |
| #8 | Reader/viewer | Reader crate/GUI tests cover parsing, navigation, search and OS-browser handoff; first-page rendering, GUI link-click and screen-reader checks remain manual gates |
| #9 | Document navigation / structure | `inspect` corpus covers outlines, geometry and rotation; JSON schema contract validates the result |
| #10 | Printing | Manual hardware checklist under `tools/print/`; no automated hardware assertion |
| #11 | Conversion | TXT/HTML/RTF input corpus generated; output comparison PENDING until conversion verbs land |
| #12 | Redaction | Deep-scan harness ready with `--redacted-dir`; feature output check PENDING until redaction lands |
| #13 | Insert tools | Implemented verbs covered by CLI grammar/help, JSON contracts and crate tests; `equivalence_suite.py` runs the shared insert-controller byte-equality test |
| #14 | Compression / editing | Hook PENDING until its verb is implemented; harness will pick it up from grammar |
| #16 | Scanning / image import | Image corpus generated; end-to-end check PENDING until the verb lands |
| #17 | Form tools | `form` fixtures and JSON contract covered by the contract suite and crate tests; equality with the GUI form controller test runs in `equivalence_suite.py` |
| #18 | Security / permissions | Encrypted corpus and password precedence covered; verb-level checks PENDING where stubs remain |
| #19 | Signature verification | Structural dummy signature objects generated (no key material); `--verify-command` matrix PENDING until `verify` exists |
| #20 | OCR | `ocr`/`langpack` covered by CLI grammar/help, JSON schemas, real-helper pipeline tests and the committed word-recall gate; see [docs/ocr.md](ocr.md) |
| #21 | This toolkit | All harnesses in this document |
| #22 | Batch / packaging | Batch cadence benchmark; package content/install/offline smokes run in the release workflow ([release.md](release.md)) |
| #23 | Platform polish | Manual platform matrix in the release checklist |
| #24 | Accessibility / performance hardening | Per-workspace AccessKit tests and string lint are automated; archived audit and benchmark report record manual/reference gates as PENDING ([accessibility audit](../tools/verify/accessibility-audit-2026-12-18.md), [benchmark report](../tools/verify/bench_reports/hardening-2026-12-18.md)) |

## Manual hardware and platform gates

- Printer/scanner matrix for issue #10 using `tools/print/` helpers on each
  supported OS; record the device, driver and paper size.
- X11 and Wayland window smoke on Linux desktops where a display is available.
- Egress capture during a full GUI walkthrough, asserting zero
  product-originated connections.
- Keyboard and screen-reader audit using the accessibility template.
- Release benchmark on the reference-class machine in `--mode release`.

## Known pending items

- Conversion outputs, batch cadence, first-page render, cancel/UI-stall and
  session restore. Package-content notice verification is now automated in the
  release workflow (`tools/release/audit_package.py`). CBR truth data is now
  generated locally (RAR4/RAR5 stored archives with image pages) and exercised
  by the reader tests; OS print-dialog walks remain manual.
  OCR accuracy is no longer pending: the clean English word-recall gate runs
  locally with a real helper (see `tools/verify/ocr/`).
- Exit codes 1/7/8/9 in the black-box suite (covered by Rust dispatch tests).
- Per-verb dedicated equivalence tests for operations that currently inherit
  coverage from a shared controller family (listed by
  `equivalence/coverage-gaps`); full OS GUI automation.
- Hard egress blocking where namespace privileges are refused and all
  packet-capture assertions.
- Real-window X11/Wayland smoke in CI.
- Release benchmarks on reference hardware (quick mode is advisory only).

## Release-gate checklist

1. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, `cargo check --workspace`, `cargo deny check`.
2. `python tools/check_workspace.py` and `python tools/check_gui_strings.py`.
3. `python tools/verify/verify_all.py --out <OUTPUT_DIR> --fast` with zero fails
   (includes the equivalence suite; quick benchmark results are advisory).
4. `python tools/verify/offline_audit.py --self-test` and `--runtime` where supported.
5. `python tools/verify/sbom_audit.py --out <OUTPUT_DIR> --self-test` with zero fails.
6. Standard CI green on all three OS jobs, including the Linux offline runtime
   step (PENDING is acceptable there when namespace privileges are unavailable).
7. Manual hardware, platform, accessibility and egress-capture gates recorded.
8. Release benchmark on the reference class attached; PENDING items signed off
   or explicitly deferred.
