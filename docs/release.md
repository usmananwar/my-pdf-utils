# Release process

This page documents how packages are versioned, built, validated and published.
Packaging assets live in [`packaging/`](../packaging/README.md) and
`tools/release/`; the workflow is
[`.github/workflows/release.yml`](../.github/workflows/release.yml).

## Versioning and tags

- The single source of version truth is `[workspace.package].version` in
  `Cargo.toml` (`0.1.0` today). The CLI/GUI `--version` output reports it.
- Release tags are `v<version>` (for example `v0.1.0`) and must match the
  workspace version. The resolve job fails if they differ, so bump the version
  before tagging.
- Every release before 1.0 is a **technical preview**: the GitHub release is
  created as a **draft prerelease**. It can be published after review, but it
  must not be presented as v1.0 feature parity.
- Artifact names are
  `my-pdf-utils-<version>-<platform>-<arch>[-setup].<ext>`.

## Workflow

Triggers:

- push of a tag matching `v*`;
- `workflow_dispatch` (available once this file is on the default branch; builds
  artifacts but does not create a release).

Jobs and least-privilege permissions:

| Job | Runner | Produces |
| --- | --- | --- |
| `resolve` | ubuntu | version/tag/commit/SOURCE_DATE_EPOCH; tag/version check |
| `reproducibility` | ubuntu | CLI built twice in separate target dirs; byte comparison |
| `linux` | ubuntu | AppImage, `.deb`, `.rpm`, audit + install/OCR/uninstall smoke; `.rpm` also installed/removed in a Fedora container |
| `windows` | windows | Inno Setup `.exe`, portable ZIP, audit + install/OCR/uninstall smoke + portable ZIP smoke |
| `macos` | macos | universal `.dmg`, audit + mount/launch/OCR smoke |
| `release` | ubuntu | merged checksums, release notes, draft prerelease (tags only) |

The install smokes run on the hosted runners, not on clean VMs: Windows
installer and portable ZIP, macOS DMG, Linux AppImage/`.deb`, and the `.rpm`
inside a Fedora container (`packaging/linux/smoke-rpm.sh`, `fedora:45` by
default). They install, launch (CLI, GUI `--smoke-exit`, bundled-helper OCR)
and remove, with a reinstall/upgrade pass where the package manager supports
it, asserting the installed paths are gone. A full clean-VM install matrix,
real hardware and the hard egress guarantees remain manual gates
([limitations.md](limitations.md), [verification.md](verification.md)).

The workflow has `contents: read` by default; only the `release` job gets
`contents: write` to upload a draft release with the default `GITHUB_TOKEN`.
There are no other secrets and no deployment credentials.

## Validating a release without publishing

GitHub only offers `workflow_dispatch` for workflows on the default branch, so
validation uses a tag that points at a commit containing the workflow
(`usman_develop` during integration):

```sh
git fetch origin
git tag -a v0.1.0 -m "my-pdf-utils 0.1.0 technical preview" origin/usman_develop
git push origin v0.1.0
gh run list --workflow release.yml --limit 5
gh run watch <run-id>
```

The run leaves a **draft prerelease** with the artifacts. Download and inspect
them with `gh release download v0.1.0 --pattern ... --dir ...`. If the tag was
only a validation tag, delete it and the draft release afterwards:

```sh
gh release delete v0.1.0 --yes
git push origin :refs/tags/v0.1.0
git tag -d v0.1.0
```

Keep the tag/release when the artifacts are the actual technical preview; the
release notes say what is included.

## Reproducible builds

Inputs pinned in the repository:

- Rust toolchain `1.88.0` (`rust-toolchain.toml`) and the committed
  `Cargo.lock` (`--locked` everywhere);
- exact dependency versions in the workspace manifests;
- OCR helper and traineddata versions/SHA-256 in `packaging/pins.json`
  (Windows helper installer and both traineddata files);
- `SOURCE_DATE_EPOCH` set from the tagged commit time in every release job.

The `reproducibility` job builds `mpdfu` twice into clean target directories
with `CARGO_INCREMENTAL=0` and compares SHA-256; a mismatch fails the run and
prints the first differing bytes. Documented variance between platforms and
machine images:

- Different linkers, SDKs and CPU features can change code generation for the
  same source (`--release` uses the runner's default target CPU for the
  platform).
- Windows release builds use the static C runtime
  (`RUSTFLAGS=-C target-feature=+crt-static`) so no Visual C++
  redistributable is required; the UCRT ships with Windows 10+.
- The macOS universal binaries are `lipo` combinations of two targets; the
  DMG's compression and file metadata depend on the macOS image.
- Linux bundles the Tesseract/leptonica and graphics libraries installed on the
  Ubuntu runner; their versions change with the runner image. Windows uses the
  pinned Tesseract installer. macOS uses Homebrew packages at their current
  versions. Each package's `build-info.json` and SBOM record what was actually
  shipped.
- Installer containers (Inno Setup, hdiutil, fpm) embed their own timestamps
  unless suppressed; the checksums identify the exact distributed files.

Independent rebuild: check out the same commit with the same toolchain and
lockfile, run the same `cargo build --locked --release` commands (or
`packaging/<platform>/build-*.sh`), and compare binary hashes with the
`reproducibility` job's output. Package hashes are expected to differ where
container metadata varies; the binary inside should match.

## Third-party notices and SBOM

Each build job runs `tools/verify/sbom_audit.py --self-test` (deterministic
SPDX-style inventory + license policy from `deny.toml`) and
`tools/release/make_notices.py` (license texts grouped from the local Cargo
registry plus the OCR helper notice). Both are copied into the package and
uploaded with the artifacts. `packaging/pins.json` records the bundled helper
sources and hashes.

The release notes are rendered from
[`packaging/release-notes-template.md`](../packaging/release-notes-template.md)
with the version, tag, commit, date, SBOM digest and artifact checksums. They
state explicitly that this is a technical preview and list the known
limitations.

## Signing and notarization hooks (optional)

Builds are unsigned by default and documented as such. If signing material is
provided, add steps at these points (never commit secrets):

- **Windows**: after `packaging/windows/build-windows.ps1`, sign the setup
  executable with `signtool` using a certificate from a secret (`WINDOWS_CERTIFICATE`,
  `WINDOWS_CERTIFICATE_PASSWORD`). Sign `bin\*.exe` before the installer is
  built if you want the payload signed too.
- **macOS**: after the ad-hoc signing in `build-dmg.sh` (or replace it), import a
  Developer ID certificate into a temporary keychain (`MACOS_CERTIFICATE`,
  `MACOS_CERTIFICATE_PASSWORD`), run `codesign --options runtime` on the app,
  then `xcrun notarytool submit ... --wait` and `xcrun stapler staple` on the DMG
  (`APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD`).
- **Linux**: sign `.deb`/`.rpm`/AppImage with your repository key in a later
  step; the packages are currently unsigned.

The workflow runs without any of these secrets. Users get the OS warning
guidance in [install.md](install.md).

## Release checklist

1. Version bumped in `Cargo.toml` (and any dependent metadata), `CHANGELOG.md`
   updated, limitations reviewed.
2. `cargo fmt --all --check`, clippy with `-D warnings`, `cargo test --workspace`,
   `cargo deny check`, `python tools/check_workspace.py`,
   `python tools/verify/verify_all.py --out <tmp> --fast` pass locally.
3. `python tools/verify/docs_links.py` passes.
4. Push the tag and watch the release workflow: all three platform jobs, the
   reproducibility job, and the draft release succeed.
5. Download each artifact, verify `SHA256SUMS`, and review the release notes,
   notices and SBOM.
6. Publish the draft prerelease (or delete the validation tag/release).
7. Manual hardware/platform gates stay open until executed and recorded
   ([verification.md](verification.md)).
