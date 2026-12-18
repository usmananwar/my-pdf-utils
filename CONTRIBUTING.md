# Contributing to my-pdf-utils

Thanks for helping. This is an offline, local-first Rust project with a CLI
(`mpdfu`) and a desktop GUI (`my-pdf-utils`).

## License of contributions (inbound = outbound)

The project is dual-licensed **MIT OR Apache-2.0**. By submitting a
contribution you agree to license it under the same terms. There is no CLA.

Sign off every commit to certify the Developer Certificate of Origin (DCO,
<https://developercertificate.org/>):

```sh
git commit -s -m "pages: fix rotation of inherited page boxes"
```

The sign-off is a `Signed-off-by: Your Name <you@example.com>` trailer. Commits
without it are asked to amend (`git commit --amend -s`).

## Setup

- Rust **1.88.0** - pinned in `rust-toolchain.toml`; rustup installs it.
- Python **3.11+** for the verification and packaging tools (standard library;
  some QA extras use `pillow`).
- Linux GUI builds need `pkg-config libwayland-dev libxkbcommon-dev libx11-dev
  libgl1-mesa-dev libegl1-mesa-dev`.
- For real OCR tests: a local Tesseract helper and English data, exported as
  `MPDFU_TESSERACT` and `TESSDATA_PREFIX` exactly like CI (see
  [docs/ocr.md](docs/ocr.md) and [tools/ocr/README.md](tools/ocr/README.md)).
  OCR-dependent tests fail loudly when either variable is missing; they do not
  skip, so set both before `cargo test --workspace` (the non-OCR tests still
  run without them).

## Build, test, run

```sh
cargo build --workspace
cargo run -p mpdfu-cli -- --help
cargo run -p mpdfu-gui -- --smoke-exit     # headless GUI smoke
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
python tools/check_workspace.py
python tools/check_gui_strings.py
python tools/verify/verify_all.py --out <tmp-dir> --fast
```

CI runs the same gates on Windows, macOS and Linux. The extended nightly
workflow runs longer fuzz and benchmark checks. See
[docs/verification.md](docs/verification.md).

## Branch and review workflow

- `usman_develop` is the integration branch. `develop` is the protected
  promotion branch: a workflow promotes `usman_develop` into `develop`; never
  push to `develop` (or `main`) directly.
- Branch from up-to-date `usman_develop`:
  `git switch usman_develop && git pull --ff-only && git switch -c agent/<n>`.
- Keep commits focused and signed off. Rebase/merge `origin/usman_develop` as
  needed; resolve conflicts rather than dropping others' changes.
- Open a pull request only if the maintainer asks; the normal integration path
  is a reviewed merge into `usman_develop` followed by the promotion workflow.
- PRs/issues should say what changed, why, user-visible impact, tests run, and
  any manual gate that remains. Never attach private documents or customer
  data - generate fixtures instead.

## Code and dependency policy

- Workspace layering is enforced: frontends -> domains -> engine -> runtime.
  A domain never depends on another domain or a frontend.
- `unsafe` is forbidden in the workspace; errors use the typed `MpdfuError`
  taxonomy (no panics in product paths).
- The product is **offline**: no network, telemetry or auto-update crates or
  calls. `tools/verify/offline_audit.py` enforces this.
- New dependencies need a permissive license compatible with `deny.toml`,
  a pinned version, Rust 1.88 compatibility, and a note in the PR. Prefer the
  standard library and existing crates. `cargo deny check` must pass; do not
  add a crate to the lockfile without updating the lock in the same change.
- Keep `Cargo.lock` and `rust-toolchain.toml` intact unless the change requires
  a justified dependency/toolchain update.

## Tests and documentation

- Add unit/integration tests for behaviour and errors in the owning crate.
- CLI changes update the contract files: `cli-grammar.json`, help text,
  JSON schemas and `crates/mpdfu-cli/README.md`.
- GUI strings go through the `TextId` bundle (`en.json`); no raw UI strings.
- Update the relevant `docs/*.md` guide. All relative links must resolve
  (`python tools/verify/docs_links.py`).
- Scripts live under `tools/` (or `packaging/` for release assets), are
  cross-platform where practical, and never write into the repository during
  checks.

## Packaging

Release/installer work is documented in [packaging/README.md](packaging/README.md)
and [docs/release.md](docs/release.md). Pins for bundled third-party assets
live in `packaging/pins.json`; update them with a fresh SHA-256 and a note.

## Reporting

- Bugs/features: <https://github.com/usmananwar/my-pdf-utils/issues>
- Security problems: follow [SECURITY.md](SECURITY.md) (private reporting).
- Be respectful and constructive in every interaction.
