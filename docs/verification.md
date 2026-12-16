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
python tools/verify/security_suite.py --mpdfu target/debug/mpdfu --skip-cargo
python tools/verify/benchmark.py --out <OUTPUT_DIR> --mode quick
python tools/verify/accessibility.py --skip-cargo
python tools/verify/sbom_audit.py --out <OUTPUT_DIR> --self-test
python tools/verify/docs_links.py
```

Each script prints a structured `N pass, M fail, K pending` summary, can write
a JSON report with `--report-json`, and exits non-zero **only** on real
failures. A `PENDING` line always carries a reason; absent features are never
silently skipped and are never reported as passes.

On Windows, substitute `target\debug\mpdfu.exe` for the binary path. The
scripts auto-detect the correct default binary name.

## Harness inventory

| Script | Purpose |
| --- | --- |
| `verify_common.py` | Shared helpers: CLI runner with timeouts, PASS/FAIL/PENDING report accumulator, dependency-free JSON Schema validator, repo-relative paths |
| `fixtures.py` | Deterministic fixture/corpus builders, hash manifest, rebuild check, cleanup |
| `offline_audit.py` | Static network/update import and direct-dependency audit, optional egress-blocked runtime, injection self-test |
| `contract_suite.py` | Grammar/help snapshot, JSON schema validation, exit-code matrix, password precedence, safety flags, GUI/CLI equivalence hook |
| `security_suite.py` | Malformed-input fuzz runner, fault-injection aggregation, secret sentinel sweep, redaction deep scan, signature matrix helper |
| `benchmark.py` | Machine/OS/cache/corpus/repetitions/statistics, measured-vs-budget report, PENDING for unmeasurable operations |
| `accessibility.py` | String-bundle lint, bundle structure, GUI theme tests, manual audit template check |
| `sbom_audit.py` | Deterministic SPDX-style inventory, license policy against `deny.toml`, notices, reproducibility, injection self-test |
| `docs_links.py` | Relative Markdown link check |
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
| `core` | yes | basic and multi-page; PDF versions 1.4/1.5/1.7/2.0; letter/A4/custom geometry; rotation; outlines; annotations; forms; synthetic valid and cryptographically invalid signatures; image-only scans; tagged; attachment; RC4-encrypted sample (reusing `tools/fixtures/generate_fixtures.py`) |
| `malformed` | yes | 120 deterministic truncated/mutated files by default (count is a parameter) |
| `images` | yes | PNG, BMP and PPM generated with `zlib`/`struct` only |
| `containers` | partial | ePub (stored `mimetype` + OCF container) and CBZ (stored ZIP of images) generated; CBR emits `cbr-pending.json` because a deterministic, legal pure-Python RAR writer is not available from the standard library |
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
determinism check, offline source audit, CLI contract suite, security suite
(with nested cargo tests skipped, since the main test step covers them), quick
benchmark, accessibility lint and SBOM/license audit. The standard suite stays
well inside the 30-minute-per-platform budget; its scale is a smoke run, not a
release measurement.

The nightly/extended workflow (`.github/workflows/ci-extended.yml`) is
manually dispatchable and scheduled. It runs a larger malformed corpus with a
60-second per-file bound, the envelope benchmark on demand, and the offline
runtime suite. Its documented budget is 60 minutes; it is advisory and never
blocks the standard merge gate.

X11 and Wayland smoke tests are documented as manual platform gates. The
automated GUI smoke uses the headless `--smoke-exit` path so it does not
depend on a display server; adding a real-window smoke is optional and
non-blocking because display servers are unreliable on hosted runners.

## Contract coverage

The contract suite discovers implemented verbs from `crates/mpdfu-cli/cli-grammar.json`
at run time, so a newly implemented feature is picked up automatically and an
absent one is reported PENDING. Current coverage:

- grammar snapshot: verb order, 12 global flags, exit codes 0-9, password
  precedence declaration;
- help snapshot: root help plus one help page per verb;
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
corresponding real verbs exist. The GUI/CLI equivalence harness is a documented
hook: compare the structural JSON envelope (`command`, `exit_code`, `outputs`,
`result`) of the same operation driven through GUI job automation once that
automation exists.

## Offline and privacy

`offline_audit.py` scans Rust sources for socket/network/HTTP/TLS/telemetry/
update APIs and scans *direct* dependencies declared in manifests. Identifiers
such as a hyperlink colour constant do not false-positive because patterns are
word-boundary matched. Entries in `Cargo.lock` are reported as informational:
they are transitive and are policy-checked by `cargo deny check`, not
product-originated network code. A per-file/per-token allowlist with a written
reason is supported at `tools/verify/offline_allowlist.json` (empty by
default). `--self-test` injects a forbidden import and dependency into a
temporary crate tree and must fail.

`--runtime` re-runs the test suite with `--offline`. On Linux it uses
`unshare -n` when available for a hard egress block; elsewhere it sets
dead-end proxy variables and states plainly that this is best effort, not a
packet-capture guarantee. A packet-capture assertion of "zero product-originated
connections" is therefore a manual platform gate, not a claimed automated
result. The link-click path (handing external URLs to the OS browser rather
than opening them in-process) is reported PENDING until the reader feature
lands.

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
extract/rotate on a generated typical document. With `--envelope` it also
measures inspect on an on-demand document of up to 2000 pages / 500 MB. Peak
resident memory is reported where a standard-library child-process RSS API is
available, otherwise `N/A`.

Reference-class machine for the published budgets: **4 cores, 16 GB RAM, SSD,
1080p**. Quick mode (CI) uses advisory 120 s budgets so slow hosted runners do
not create flaky gates; release mode uses the documented per-operation budgets
and is meant to be run manually on the reference class. The Markdown report is
written to `<OUTPUT_DIR>/benchmark-report.md` and the structured data to
`<OUTPUT_DIR>/benchmark-summary.json`.

These operations are explicitly PENDING, never fabricated: GUI first-page
render, cancel acknowledgement/termination, UI-thread stall, OCR, conversion,
batch progress cadence, and session-restore startup.

## Accessibility

`accessibility.py` runs the existing GUI string-bundle lint, checks that the
i18n bundle parses and has no empty values, and runs the GUI crate tests that
cover theme/contrast and bundle completeness. Automated results are reported
as PASS/FAIL.

Keyboard-only, screen-reader and high-contrast reviews require a human and
real hardware. Use the template at
`tools/verify/templates/manual-accessibility-audit.md` and attach the filled
report to the release record. No GUI product code is modified by the toolkit.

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
declared license. Verifying that distributed packages actually contain the
notice files is PENDING the packaging feature. `cargo deny check` in CI remains
the authoritative advisory/ban/source gate.

## Feature issue → verification map

The black-box harnesses discover features at run time from CLI grammar and
capability probes, so a feature that lands is checked without editing these
scripts. The table records where each public feature area is covered or where
a harness hook is waiting.

| Issue | Area | Verification |
| --- | --- | --- |
| #8 | Reader/viewer | Manual first-page render, link-click and screen-reader gates; automated checks PENDING until the reader exists |
| #9 | Document navigation / structure | `inspect` corpus covers outlines, geometry and rotation; JSON schema contract validates the result |
| #10 | Printing | Manual hardware checklist under `tools/print/`; no automated hardware assertion |
| #11 | Conversion | TXT/HTML/RTF input corpus generated; output comparison PENDING until conversion verbs land |
| #12 | Redaction | Deep-scan harness ready with `--redacted-dir`; feature output check PENDING until redaction lands |
| #13 | Insert tools | Implemented verbs covered by CLI grammar/help, JSON contracts and crate tests |
| #14 | Compression / editing | Hook PENDING until its verb is implemented; harness will pick it up from grammar |
| #16 | Scanning / image import | Image corpus generated; end-to-end check PENDING until the verb lands |
| #17 | Form tools | `form` fixtures and JSON contract covered by the contract suite and crate tests |
| #18 | Security / permissions | Encrypted corpus and password precedence covered; verb-level checks PENDING where stubs remain |
| #19 | Signature verification | Signature fixtures generated; `--verify-command` matrix PENDING until `verify` exists |
| #20 | OCR | Bitmap-font ground-truth corpus generated; accuracy check PENDING until `ocr` lands |
| #21 | This toolkit | All harnesses in this document |
| #22 | Batch / packaging | Batch cadence benchmark and package notice inspection PENDING until those capabilities land |
| #23 | Platform polish | Manual platform matrix in the release checklist |
| #24 | Session / settings | Session-restore benchmark PENDING until persistence lands |

## Manual hardware and platform gates

- Printer/scanner matrix for issue #10 using `tools/print/` helpers on each
  supported OS; record the device, driver and paper size.
- X11 and Wayland window smoke on Linux desktops where a display is available.
- Egress capture during a full GUI walkthrough, asserting zero
  product-originated connections.
- Keyboard and screen-reader audit using the accessibility template.
- Release benchmark on the reference-class machine in `--mode release`.

## Known pending items

- CBR truth data, conversion outputs, batch cadence, first-page render,
  cancel/UI-stall, OCR accuracy, session restore and package-content notice
  verification.
- Exit codes 1/7/8/9 in the black-box suite (covered by Rust dispatch tests).
- GUI/CLI structural equivalence automation.
- Hard egress blocking off Linux and packet-capture assertions.
- Real-window X11/Wayland smoke in CI.
- Release benchmarks on reference hardware.

## Release-gate checklist

1. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, `cargo check --workspace`, `cargo deny check`.
2. `python tools/check_workspace.py` and `python tools/check_gui_strings.py`.
3. `python tools/verify/verify_all.py --out <OUTPUT_DIR> --fast` with zero fails.
4. `python tools/verify/offline_audit.py --self-test` and `--runtime` where supported.
5. `python tools/verify/sbom_audit.py --out <OUTPUT_DIR> --self-test` with zero fails.
6. Standard CI green on all three OS jobs.
7. Manual hardware, platform, accessibility and egress-capture gates recorded.
8. Release benchmark on the reference class attached; PENDING items signed off
   or explicitly deferred.
