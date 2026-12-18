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
python tools/verify/convert/fidelity.py --out <OUTPUT_DIR> --mpdfu target/debug/mpdfu --quick
python tools/verify/redaction/redaction_scan.py --out <TMP_DIR> --cli target/debug/mpdfu
python tools/verify/bench_hardening.py --out <TMP_DIR> --mpdfu target/release/mpdfu --full
python tools/verify/ocr/word_recall.py --out <OCR_OUTPUT_DIR>
```

`verify_all.py --fast` also runs the docs-link check, the conversion fidelity
harness and the offline injection self-test, so one command covers the full
quick toolchain.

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
| `security_suite.py` | Malformed-input fuzz, fault-injection aggregation, secret sentinel sweep, real redaction run + deep scan, sign/verify/clear matrix |
| `redaction/redaction_scan.py` | Reusable sentinel-fixture builder and real `redact --yes` deep scanner (raw bytes, objects, streams, literal text) |
| `benchmark.py` | Machine/OS/cache/corpus/repetitions/statistics, advisory quick mode, archived non-reference budget evidence, display/hardware PENDING gates |
| `bench_hardening.py` | Full on-demand envelope/OCR/cancel/instrumentation harness behind the archived release evidence report |
| `accessibility.py` | String-bundle lint, bundle structure, GUI theme tests, manual audit template check |
| `sbom_audit.py` | Deterministic SPDX-style inventory, license policy against `deny.toml`, generated notice-content coverage, reproducibility, injection self-test |
| `convert/fidelity.py` | Per-document conversion corpus and TXT/HTML/RTF/DOCX/XLSX/PPTX/image/PDF-A fidelity, page ranges, 20-item batch, OCR and checker hooks |
| `docs_links.py` | Relative Markdown link and README/verification index check |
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
| `core` | yes | basic and multi-page; PDF versions 1.4/1.5/1.7/2.0; letter/A4/custom geometry; rotation; outlines; annotations; forms; structural dummy signature objects (no key material; the second has an inconsistent `/ByteRange`); image-only scans; tagged; attachment; RC4-encrypted sample (reusing `tools/fixtures/generate_fixtures.py`). Real cryptographic sign/verify/clear truth is produced by the security suite; the dummy objects stay as negative structural inputs. |
| `malformed` | yes | 120 deterministic truncated/mutated files by default (count is a parameter) |
| `images` | yes | PNG, BMP and PPM generated with `zlib`/`struct` only |
| `containers` | yes | ePub (stored `mimetype` + OCF container), CBZ (stored ZIP of images), and CBR (deterministic stored-mode RAR4 and RAR5 archives with generated image pages) |
| `conversion` | inputs + truth | TXT/HTML/RTF inputs plus `conversion-input-truth.json` with deterministic expected text; per-format output truth, fidelity scoring and PDF/A checks belong to `tools/verify/convert/fidelity.py` |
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
determinism check, offline source audit with injection self-test, CLI contract
suite, equivalence suite, security suite (with nested cargo tests skipped,
since the main test step covers them; it still performs a real redact run and
sign/verify/clear matrix), quick benchmark, accessibility lint, SBOM/license
and generated-notice audit, docs links and the local word-recall gate. The
conversion fidelity harness is deliberately kept out of the standard matrix to
protect its time budget; it runs in `verify_all.py` locally and in the extended
workflow. Linux additionally runs the offline runtime audit: it probes `unshare -n` and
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
on demand, the full conversion fidelity harness, and the offline runtime suite.
Its documented budget is 60 minutes; it is advisory and never blocks the
standard merge gate. **GitHub only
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
- real exit codes 0, 1, 2, 3, 4, 5, 6, 7 and 8 (success, negative verification,
  usage, missing input, password, unsupported input, output collision, batch
  partial failure, cancellation);
- password precedence (flag over environment over stdin), non-interactive
  closed-stdin behaviour, and absence of secret material in stdout/stderr;
- dry-run writes nothing, deterministic naming, `--yes` does not bypass a
  collision, `--overwrite` replaces atomically.

Code 1 is produced here by a real completed signature verification, 7 by a
real mixed batch with a missing input, and 8 by a real batch cancellation via
a watched cancel file. Code 9 (internal error) is intentionally not triggered
by a black-box client; it is exercised by the Rust dispatch contract test with
an injected handler and is reported PENDING in the CLI suite with that reason.

`equivalence_suite.py` discovers tests with `cargo test -- --list` and fails if
a required one is missing. The wired representative tests cover: page tools
(`gui_controller_and_cli_produce_equivalent_documents`,
`screen_controller_matches_cli_dispatch`), forms
(`gui_controller_and_cli_produce_identical_outputs`), insert/flatten
(`gui_form_and_cli_dispatch_produce_equivalent_documents`), compression
(`compress_preview_and_job_agree_with_the_written_output`), redaction
(`redact_confirmation_removes_sentinel_and_paints_black` plus the two deep-scan
geometry tests), image/convert (`gui_image_form_and_cli_args_build_equivalent_tasks`,
`convert_form_and_cli_args_build_equivalent_tasks`), batch
(`batch_form_and_cli_are_equivalent`), the in-place edit workspace
(`edit_workspace_matches_direct_domain_commands`), OCR
(`cli_and_gui_forms_build_equivalent_tasks`,
`non_default_languages_are_equivalent_between_cli_and_gui`), security
(`gui_and_cli_paths_produce_equivalent_documents` for encryption and
`signing_workspace_signs_verifies_and_clears` for signing), and global options
(`cli_and_screen_contexts_agree_on_global_options`). A verb is reported PASS
when its controller family has a passing byte-level representative test, with
the exact test name in the detail; coverage is explicitly **representative,
not a per-verb GUI test**. `inspect` is read-only and `scan` needs scanner
hardware, so both remain honestly PENDING. Full OS-level GUI automation stays a
manual future gate; compare and annotation workspaces have no CLI verb to
compare and are covered by their crate tests instead.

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
  stdout/stderr and scans the real redaction output file for raw sentinel
  bytes. A positive/negative scanner self-test is built in; `--redacted-dir`
  can add externally produced outputs.
- **Redaction deep scan:** `redaction/redaction_scan.py` builds a sentinel PDF,
  runs the real `redact --yes` CLI and asserts the targeted sentinel is absent
  from raw bytes, object/stream bodies, decompressed streams and literal text
  while outside-rectangle text stays searchable. The security suite invokes it
  on every run and deep-scans its output again; the scanner has its own
  positive/negative self-test.
- **Signature matrix:** a real self-signed signature is created with `sign`,
  the trust anchor is exported, and `verify` must return 0 with the anchor and
  1 without it, on a corrupted signature and on an unsigned document. `clear
  --all --yes` then removes the signature and the cleared copy must verify as
  negative (1). The signing passphrase must never appear in CLI output.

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
The same numbers are committed in machine-readable form at
[`tools/verify/bench_reports/hardening-2026-12-18.json`](../tools/verify/bench_reports/hardening-2026-12-18.json).
`benchmark.py` loads that archive on every run: cancel acknowledgement and
integrity, OCR time and word recall, 2,000-page conversion (TXT/HTML/DOCX/
XLSX/PDF-A), batch cadence, headless search, envelope operations, headless
memory working sets and headless session restore are reported as `ADVISORY`
evidence with their measured values and an explicit non-reference caveat.
Obsolete "not measured here" PENDING lines were removed; none of these lines is
a release PASS, and quick-mode smoke timings never become release budgets.

Reference-class machine for the published budgets: **4 cores, 16 GB RAM, SSD,
1080p**. Quick mode (CI) is labelled `ADVISORY`: it uses relaxed 120 s budgets
purely to catch launch/hang failures, records `advisory_within_budget`, and its
numbers are explicitly **not** release results and never count as release
PASS. Release mode uses the documented per-operation budgets with real
`within_budget` gating and is meant to be run manually on the reference class.
The Markdown report has an explicit Status column and advisory annotations, and
is written to `<OUTPUT_DIR>/benchmark-report.md`, with structured data in
`<OUTPUT_DIR>/benchmark-summary.json`.

Only the gates that genuinely need a display, a cold cache, the reference
class or a human remain PENDING, each naming its headless counterpart:
interactive first-page visibility, interactive painting during a 500 MB
conversion, interactive painting of 10 restored tabs, a provably cold-cache
window start, a portable peak-RSS sample of a 2,000-page interactive session,
and the full reference-class re-run with dropped caches. The headless
counterparts (E-1 open+first-page sums, E-4 by-size split, E-7 word recall,
UI poll/frame stall, session RSS, 10-tab model restore and cancel integrity) are
cited as non-reference ADVISORY evidence, never as interactive or reference
sign-off. Run `bench_hardening.py --full` on the documented reference class for the
actual release numbers (it compares the published budgets directly, with no
advisory mode).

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
declared license. The audit now also runs `tools/release/make_notices.py` into
the caller's output directory and asserts that the generated third-party
notices contain the required sections and an entry for every inventoried
non-workspace dependency (0 unlisted in the current run). No release artifact
is downloaded. Distributed package contents (both notice files, generated
third-party notices, OCR helper/data, SBOM and offline docs) are verified by
`tools/release/audit_package.py` in every release build and remain a manual /
release-job gate here; see [release.md](release.md) and
[packaging/README.md](../packaging/README.md). `cargo deny check` in CI remains
the authoritative advisory/ban/source gate.

## Feature issue → verification map

The black-box harnesses discover features at run time from CLI grammar and
capability probes, so an additive verb is checked without editing these
scripts. "Automated" below means a check run by CI or `verify_all.py`;
"manual" means an honest PENDING gate recorded in this document.

| Issue | Area | Automated verification | Manual / remaining gate |
| --- | --- | --- | --- |
| #1 | Repository bootstrap | README/docs index and relative links via `docs_links.py` | none |
| #2 | Workspace, CI, dependency gates | fmt/clippy/check/test/deny in CI; offline static audit; SBOM policy audit | none |
| #3 | Runtime safety | 120+ malformed fuzz inputs, typed outcomes, no panic/hang; runtime/engine safety tests aggregated by the security suite | OS-level disk-full / kill-mid-operation injection is not portable in a stdlib script |
| #4 | Core document engine | `inspect` JSON schema contract, core fixture corpus, pages equivalence family, fuzz | none |
| #5 | CLI framework and contracts | Grammar/help snapshot, 0–8 real exit codes, password precedence, safety flags, deterministic naming; code 9 via Rust dispatch test | intentionally unreachable code 9 stays PENDING in the black-box matrix |
| #6 | Page tools | Grammar/help, pages equivalence family, typical-document benchmark | none |
| #7 | GUI shell and shared UX | Headless `--smoke-exit`, AccessKit string/completeness tests | real-window, keyboard and screen-reader passes |
| #8 | Reader/viewer (PDF, ePub, CBR/CBZ) | Reader/GUI crate tests; ePub/CBZ and RAR4/RAR5 CBR fixtures generated deterministically; archived headless search timing | interactive first page, GUI link click-through, screen reader |
| #9 | Create (image-to-PDF, scanner, OCR hook) | Image corpus, image2pdf equivalence, scanner helper parse/type-check in CI, scanned OCR path in fidelity harness | physical scanner/capture device |
| #10 | Virtual printing | Static helper checks where present | printer/scanner matrix under `tools/print/` (issue still open) |
| #11 | In-place editing workspace | `edit_workspace_matches_direct_domain_commands` byte-equality equivalence | interactive undo/redo gestures |
| #12 | Compression and true redaction | `compress` equivalence; real `redact --yes` deep scan plus redaction equivalence tests | none |
| #13 | Insert tools and presets | Insert family equivalence, grammar/help, crate tests | none |
| #14 | Annotation tools and inventory | GUI annotation/whiteout crate tests; annotation fixture | no CLI verb to compare; interactive click-through |
| #15 | Visual comparison | Compare engine/GUI crate tests and planted-difference fixture pair | no CLI verb to compare; interactive difference navigation |
| #16 | Offline OCR | `ocr`/`langpack` grammar/help, two equivalence tests, word-recall helper gate, fidelity scanned path | helper/data must be installed locally where invoked |
| #17 | Form tools | Form fixture, JSON contract, forms equivalence test, exchange-format crate tests | none |
| #18 | Encryption and permissions | Encrypted fixture, password precedence, security family equivalence, permission flags | none |
| #19 | Signing and verification | Sign/verify/clear matrix, trust-anchor export, negative cases, signing workspace equivalence | none |
| #20 | Batch processing | Batch family equivalence, real exit 7/8, archived cadence evidence | full ≥60 s cadence is ADVISORY on non-reference hosts |
| #21 | Verification toolkit | Every harness in this document via `verify_all.py` | manual gates listed below |
| #22 | Packaging, notices, SBOM | Generated notice-content coverage, SPDX inventory/reproducibility, release `audit_package.py` | installing/VM/container artifact smoke; no release download in fast QA |
| #23 | Conversion suite | Full fidelity corpus, per-format truth and page/batch contracts, PDF/A structural checks, conversion equivalence | independent PDF/A checker only when installed; reference-class timings |
| #24 | Accessibility and performance hardening | Per-screen AccessKit assertions, string lint, archived benchmark evidence | keyboard/screen-reader/contrast, first-page display, cold cache, reference hardware |

## Manual hardware and platform gates

- Printer/scanner matrix for issue #10 using `tools/print/` helpers on each
  supported OS; record the device, driver and paper size.
- X11 and Wayland window smoke on Linux desktops where a display is available.
- Egress capture during a full GUI walkthrough, asserting zero
  product-originated connections.
- Keyboard and screen-reader audit using the accessibility template.
- Release benchmark with `bench_hardening.py --full` on the reference-class
  machine; attach the archived report and any new measurements.

## Known pending items (honest gates only)

- **Display/interactive:** first-page visibility, display composition during a
  500 MB conversion, painting of 10 restored tabs, real-window X11/Wayland
  smoke, GUI link click-through, keyboard-only walkthrough, screen-reader and
  high-contrast/100–200% visual review. Headless counterparts are archived as
  non-reference evidence, not claimed as these gates.
- **Cold cache and reference hardware:** provably cold file-cache start, portable
  2,000-page interactive peak-RSS sample, full reference-class (4 cores /
  16 GB / SSD / 1080p, idle) re-run with dropped caches.
- **Environment/tooling:** hard egress blocking where namespace privileges are
  refused (dead-end proxies are best effort), all packet-capture assertions,
  an independent PDF/A checker when none is installed, and a local OCR helper
  where a harness needs one. These report PENDING with the exact blocker.
- **Portability:** OS-level disk-full / rename-failure / kill-mid-operation
  injection; install/VM/container artifact smokes and physical printer/scanner
  matrices. Installed package contents are audited in the release workflow,
  not by downloading artifacts in fast QA.
- **Coverage shape:** no full OS-level GUI automation; the equivalence harness
  reports representative controller/byte-level coverage and lists `inspect`
  (read-only) and `scan` (hardware) as explicit gaps. Exit code 9 is covered by
  the Rust dispatch test and stays PENDING in the black-box matrix by design.
- Conversion outputs, OCR accuracy, CBR truth data, generated notice contents,
  redaction real output, signature matrix and real batch exit codes 1/7/8 are
  **no longer pending**; see the feature map above and the archived evidence.

## Release-gate checklist

1. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, `cargo check --workspace`, `cargo deny check`.
2. `python tools/check_workspace.py` and `python tools/check_gui_strings.py`.
3. `python tools/verify/verify_all.py --out <OUTPUT_DIR> --fast` with zero fails
   (includes equivalence, conversion fidelity, docs links and the offline
   injection self-test; quick benchmark results are advisory and long budgets
   point at the archived evidence). Drop `--fast` for a full local pass.
4. `python tools/verify/offline_audit.py --self-test` and `--runtime` where supported.
5. `python tools/verify/sbom_audit.py --out <OUTPUT_DIR> --self-test` with zero fails,
   including generated notice-content coverage.
6. Standard CI green on all three OS jobs, including the Linux offline runtime
   step (PENDING is acceptable there when namespace privileges are unavailable).
7. Manual hardware, platform, accessibility and egress-capture gates recorded.
8. Release benchmark on the reference class attached; PENDING items signed off
   or explicitly deferred.
