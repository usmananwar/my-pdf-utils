# Architecture

`my-pdf-utils` is an offline, local-first PDF utility suite written in Rust.
It ships two frontends — a scriptable CLI (`mpdfu`) and a desktop GUI
(`my-pdf-utils`) — over one shared document engine and a set of feature
domains. This document describes the workspace layout; feature domains are
implemented as their work lands, and a verb that is not implemented yet
reports a clear "not implemented yet" error instead of failing silently.

## Layering and dependency direction

The workspace is a strictly acyclic stack. Arrows mean "depends on":

```
mpdfu-cli (binary: mpdfu)        mpdfu-gui (binary: my-pdf-utils)
        \                              /
         v                            v
   feature domains:  mpdfu-pages  mpdfu-editing  mpdfu-conversion
                     mpdfu-ocr    mpdfu-forms    mpdfu-security  mpdfu-batch
                              \        /
                               v      v
                          mpdfu-engine
                               |
                               v
                          mpdfu-runtime
```

Rules:

- Frontends depend on domains, the engine, and the runtime. Nothing depends
  on a frontend.
- Domain crates depend only on `mpdfu-engine` and `mpdfu-runtime` — never on
  a frontend and never on another domain. Cross-domain behaviour is composed
  by the frontends (or, later, by the engine), not by domain-to-domain calls.
- `mpdfu-engine` depends only on `mpdfu-runtime`.
- `mpdfu-runtime` depends on no workspace crate and no third-party crate.
- `tools/check_workspace.py` verifies this graph from `cargo metadata`;
  run it after changing any `Cargo.toml` dependency edge.

## Crate map and ownership

Naming pattern: every package is `mpdfu-<area>`, lives in
`crates/mpdfu-<area>/`, and the area suffix is also the domain identifier used
in registration (`pages`, `ocr`, …). A worker who owns an area owns that whole
directory — its `Cargo.toml`, sources, and tests — and touches nothing else
except the shared files listed under "Parallel work" below.

| Package | Path | Kind | Owns | May depend on |
| --- | --- | --- | --- | --- |
| `mpdfu-runtime` | `crates/mpdfu-runtime` | library | Errors (`MpdfuError`), config API, logging API, atomic-I/O API, key-store API, command/screen registration types | — |
| `mpdfu-engine` | `crates/mpdfu-engine` | library | The shared document engine interface (`PdfEngine`); all parsing/rendering lands here | runtime |
| `mpdfu-pages` | `crates/mpdfu-pages` | library | Core page tools domain | engine, runtime |
| `mpdfu-editing` | `crates/mpdfu-editing` | library | Editing/redaction domain | engine, runtime |
| `mpdfu-conversion` | `crates/mpdfu-conversion` | library | Conversion domain | engine, runtime |
| `mpdfu-ocr` | `crates/mpdfu-ocr` | library | OCR domain | engine, runtime |
| `mpdfu-forms` | `crates/mpdfu-forms` | library | Forms domain | engine, runtime |
| `mpdfu-security` | `crates/mpdfu-security` | library | Security/signing domain | engine, runtime |
| `mpdfu-batch` | `crates/mpdfu-batch` | library | Batch domain | engine, runtime |
| `mpdfu-cli` | `crates/mpdfu-cli` | library + binary `mpdfu` | CLI frontend: aggregates domain commands, `--help`/`--version`, dispatch | all layers below |
| `mpdfu-gui` | `crates/mpdfu-gui` | library + binary `my-pdf-utils` | GUI frontend: aggregates domain screens, shell window, headless smoke path | all layers below |

Unimplemented operations return `mpdfu_runtime::MpdfuError::NotImplemented`
(see `crates/mpdfu-runtime/src/error.rs`) instead of panicking, so frontends
show a clear "not implemented yet" message. In this build the `convert` verb is
the remaining registered stub; see [limitations.md](limitations.md) for the
honest feature status.

## Registration seams (adding a verb or a screen)

The registration types live in the lowest crate,
`crates/mpdfu-runtime/src/registry.rs`, so domains can describe themselves
without depending on either frontend:

- `CommandSpec { verb, about }` — one CLI verb.
- `ScreenSpec { id, title, about }` — one GUI navigation entry.
- `DomainRegistration { domain, commands, screens }` — everything a domain
  registers. Each domain crate exposes one constant registration value,
  e.g. `mpdfu_pages::REGISTRATION`, built from its own `COMMANDS` and
  `SCREENS` tables.

Each frontend aggregates those values in exactly one place:

- CLI: the `DOMAINS` array in `crates/mpdfu-cli/src/lib.rs` drives
  `--help` output and verb lookup; the `dispatch_stub` match in the same file
  is the (frontend-owned) place that routes a verb to a domain's stub entry
  point while domains are stubs. It exists once, centrally, so the frontends
  stay thin.
- GUI: the `DOMAINS` array in `crates/mpdfu-gui/src/lib.rs` drives the shell
  window's navigation list.

To add a verb/screen to an existing domain:

1. Extend `COMMANDS`/`SCREENS` in the domain crate's `src/lib.rs` (plus its
   own tests). No other domain's files change.
2. If the entry must do more than display in `--help`/navigation, extend the
   `CommandSpec`/`ScreenSpec` type in `mpdfu-runtime` (the single shared
   types file) and handle it in the owning frontend. This is the one
   intentional shared edit, and it is small.

To add a whole new domain: create `crates/mpdfu-<area>/` following the
pattern above, then add its registration to the two frontend `DOMAINS`
arrays and its manifest to the workspace members/`[workspace.dependencies]`
in the root `Cargo.toml`.

## Offline runtime rule

The shipped software never uses the network:

- No crate in the workspace may depend on networking, telemetry, crash
  reporting, metrics-export, or self-update crates. `deny.toml` bans the
  common ones by name (`reqwest`, `ureq`, `hyper`, `curl`, TLS stacks such as
  `openssl`/`native-tls`, `sentry`, OpenTelemetry, self-updaters) and CI runs
  `cargo deny check` to enforce it.
- Runtime code must not open sockets, resolve names, or phone home through
  any other channel; document work happens on local files only. Optional
  engines or helpers for a domain, if ever needed, must run locally and be
  covered by the dependency policy below.
- The advisory database fetched by `cargo deny check` in CI is build
  tooling only; neither binary contains update or network code.

## GUI toolkit

The GUI uses **egui via eframe 0.32** (glow renderer; the `wgpu` feature is
off), with the `accesskit` feature enabled. Reasons: it is pure Rust with no
C++ build step, runs on Windows/macOS/Linux from one codebase, is high-DPI
aware through the platform windowing layer, and exposes its UI tree to
platform accessibility APIs through AccessKit. The `default-features = false`
configuration keeps the dependency surface small (no GPU-abstraction stack)
while keeping fonts, wayland/x11 support, and accessibility.

Linux builds of the GUI need system development libraries for windowing/GL
(`pkg-config`, `libwayland-dev`, `libxkbcommon-dev`, `libx11-dev`,
`libgl1-mesa-dev`, `libegl1-mesa-dev`); CI installs exactly those. The GUI
binary also has a headless path — `--smoke-exit` validates startup data and
exits 0 before any window is created — so CI never needs a display.

## Toolchain and editions

`rust-toolchain.toml` pins Rust **1.88.0**. The pin is deliberate: it is a
stable release published for every GitHub Actions runner image, it supports
edition 2024 (used workspace-wide), and it satisfies current dependency
minimums. Newer locally installed toolchains cannot be assumed to exist on
CI runners, so CI installs the pinned version explicitly and builds with
`--locked` against the committed `Cargo.lock`.

Strictness is configured centrally in the root `Cargo.toml`
(`[workspace.lints]`): `unsafe_code` is forbidden, missing docs are warned,
clippy `all` + `pedantic` are warned (and denied in CI via `-D warnings`),
and `unwrap_used`/`expect_used`/`panic` are denied outright.

## Dependency policy

`deny.toml` is the machine-checked policy; CI runs `cargo deny check`
(licenses, advisories, bans, sources). The rules:

- **Linked/bundled libraries — permissive licenses only.** The allow list is
  MIT, Apache-2.0 (including the LLVM exception variant), BSD-1/2/3-Clause,
  ISC, Zlib, BSL-1.0, Unicode-3.0 (and the older Unicode-DFS-2016),
  CC0-1.0, Unlicense, 0BSD, and MIT-0.
- **Weak copyleft (MPL-2.0, LGPL-2.1/3.0, EPL-2.0, …) — helpers only.**
  Such a license may apply only to a separate helper executable that is
  *unmodified*, is shipped as its own program, and is invoked by this
  software as a subprocess — never linked into any workspace binary or
  library, statically or dynamically.
- **Never allowed:** AGPL/GPL of any version, proprietary terms, unknown or
  unlicensed crates, wildcard dependency versions, and non-crates.io
  registries/git sources.

cargo-deny cannot distinguish "linked library" from "helper executable"
inside one dependency graph, so the committed policy is conservative:
weak-copyleft licenses fail `cargo deny check` by default. The exception
process for a genuine helper is:

1. Show the helper is a separate, unmodified executable (its own binary,
   invoked as a subprocess; no linked code in our artifacts), and record
   which workspace version pins it.
2. Add a per-crate entry under `[licenses] exceptions` in `deny.toml`
   naming the exact crate, the exact weak-copyleft license, and a reason
   stating the helper arrangement. Blanket license allows are not merged.
3. Re-run `cargo deny check`; the exception makes that one intentional
   case pass while everything else still fails closed.

Dual-licensed crates such as "MPL-2.0 OR MIT OR Apache-2.0" pass through
their permissive alternative under this policy; they are linked only under
the permissive terms. The single recorded exception today is narrow and
not a helper case: the toolkit's default-fonts crate is MIT/Apache-2.0 code
plus two embedded font files under OFL-1.1 / Ubuntu-font-1.0, so
`deny.toml` grants those two font licenses to that one crate only, with the
fonts embedded unmodified.

## Build, test, and run

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace

# CLI smoke checks (exit 0, useful text)
cargo run -p mpdfu-cli -- --version
cargo run -p mpdfu-cli -- --help

# GUI smoke check (headless, exits 0, needs no display)
cargo run -p mpdfu-gui -- --smoke-exit

# Layering check for the crate graph
python3 tools/check_workspace.py
```

## Parallel work and file ownership

- One worker owns one crate directory (`crates/mpdfu-<area>/`) including its
  `Cargo.toml`, sources, and tests. Domain workers do not edit other
  domains' source files.
- Shared files are kept minimal: root `Cargo.toml` (workspace membership and
  shared dependency versions), `Cargo.lock`, `deny.toml`,
  `.github/workflows/ci.yml`, this document, the root `README.md`, and the
  two frontend `DOMAINS` registration arrays. Changes to shared files should
  be tiny and called out in the change description; `Cargo.lock` conflicts
  are resolved by regenerating from the merged manifests
  (`cargo generate-lockfile`) rather than hand-editing.
- CI (`.github/workflows/ci.yml`) runs on Windows, macOS, and Linux with
  least-privilege permissions (`contents: read`, no secrets) and executes:
  format check, clippy with warnings denied, `cargo deny check`, workspace
  tests, a full build, and the CLI/GUI smoke commands above.
- Reusable helper scripts live in `tools/` with a usage header and no
  machine-specific absolute paths.
