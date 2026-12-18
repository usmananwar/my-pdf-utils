# Packaging and release assets

This directory owns the offline installer assets for my-pdf-utils. The release
workflow lives in [`.github/workflows/release.yml`](../.github/workflows/release.yml)
and the user-facing process is documented in
[docs/release.md](../docs/release.md).

Everything here is build-time only. No installer or product code downloads
anything: the helper, traineddata, docs, licenses, notices and SBOM are copied
into the packages during the build.

## Layout

| Path | Purpose |
| --- | --- |
| `pins.json` | Pinned third-party sources and SHA-256 (Tesseract Windows installer, tessdata_fast English/orientation data, appimagetool) |
| `release-notes-template.md` | Release notes rendered with version/commit/SBOM/checksums |
| `notices/OCR-NOTICE.md` | Attribution for the bundled OCR helper and language data |
| `ocr/configs/tsv` | The Tesseract TSV output config the OCR pipeline uses |
| `windows/mpdfu.iss` | Inno Setup installer definition |
| `windows/build-windows.ps1` | Stages, audits, zips and compiles the Windows installer |
| `windows/smoke-install.ps1` | Silent install -> launch -> OCR -> printer dry-run -> reinstall -> uninstall, then portable ZIP launch/OCR |
| `linux/build-linux.sh` | Builds the AppDir, AppImage, `.deb` and `.rpm` |
| `linux/smoke-install.sh` | AppImage run, deb install/OCR/uninstall, rpm metadata |
| `linux/smoke-rpm.sh` | Fedora container: rpm install -> launch -> OCR -> reinstall -> uninstall |
| `linux/AppRun`, `*-wrapper` | Launchers that point at the bundled OCR helper/data and private libraries |
| `linux/my-pdf-utils.desktop`, `.svg`, `io.github.usmananwar.my_pdf_utils.metainfo.xml` | Desktop integration and original icon |
| `macos/build-dmg.sh` | Universal binaries (`lipo`), dylib-bundled OCR helper, ad-hoc signing, DMG |
| `macos/smoke-install.sh` | Mount DMG, copy app, launch, OCR under a sandbox network deny |
| `macos/Info.plist`, `*-wrapper` | App bundle metadata and launchers |

Shared tooling is under [`tools/release/`](../tools/release): fetching/verifying
OCR assets, staging common docs/licenses/SBOM, generating notices and
checksums, rendering release notes, and auditing a staged package tree.

## Bundled OCR assets

- **Windows**: Tesseract 5.4.0 from the pinned community installer
  (`packaging/pins.json`), unpacked at build time with 7-Zip (never installed
  system-wide), plus its runtime DLLs and configs.
- **macOS**: Homebrew Tesseract for the runner architecture; its dylibs are
  copied into the app and rebased with `dylibbundler` (`@executable_path/lib`).
  The app binaries are universal; the helper is single-architecture
  ([docs/limitations.md](../docs/limitations.md)).
- **Linux**: the distribution Tesseract binary; its non-system shared libraries
  are copied into the package and found through `LD_LIBRARY_PATH` set by the
  launcher.
- **All platforms**: `eng.traineddata` and `osd.traineddata` from pinned
  tessdata_fast 4.1.0 with verified SHA-256. Only English ships; other languages
  come from local `mpdfu langpack install`.

The Linux packages additionally bundle `bsdtar` (the CBR comic helper) under
`/usr/lib/my-pdf-utils/bin` and the launchers set `MPDFU_BSDTAR`; Windows and
macOS use the system `tar`/bsdtar.

License texts and source attributions are generated into
`THIRD-PARTY-NOTICES.md` and shipped with `LICENSE-MIT`, `LICENSE-APACHE` and
`OCR-NOTICE.md`. The notices cover Tesseract and tessdata; the Windows helper
redistribution also carries Tesseract's runtime DLL dependencies whose full
transitive license inventory remains a release follow-up
([docs/limitations.md](../docs/limitations.md)).

## Build locally

Prerequisites: Rust 1.88 (workspace pin), Python 3.11+, plus the platform tools
(Inno Setup 6/7-Zip on Windows; Xcode CLT/Homebrew on macOS; tesseract, bsdtar
(libarchive-tools), cups-client, rpm, fpm, squashfs-tools, librsvg on Linux).
The Fedora RPM container smoke additionally needs Docker (preinstalled on the
GitHub Linux runner).

```sh
# Windows (release builds set RUSTFLAGS="-C target-feature=+crt-static")
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release -p mpdfu-cli -p mpdfu-gui -p mpdfu-conversion
powershell -ExecutionPolicy Bypass -File packaging\windows\build-windows.ps1
powershell -ExecutionPolicy Bypass -File packaging\windows\smoke-install.ps1 -Dist build\release-windows\dist

# macOS
bash packaging/macos/build-dmg.sh
bash packaging/macos/smoke-install.sh build/release-macos/dist/*.dmg

# Linux
cargo build --locked --release -p mpdfu-cli -p mpdfu-gui -p mpdfu-conversion
bash packaging/linux/build-linux.sh
bash packaging/linux/smoke-install.sh build/release-linux/dist
bash packaging/linux/smoke-rpm.sh build/release-linux/dist
```

Set `MPDFU_VERSION`, `MPDFU_TAG`, `MPDFU_COMMIT` and `SOURCE_DATE_EPOCH` to
match the release when reproducing the workflow; `BUILD_DIR` and
`CARGO_TARGET_DIR` relocate outputs.

## Reproducibility and signing

`docs/release.md` documents pinned inputs, the byte-comparison rebuild job,
platform variance, and the optional signing/notarization hook points. Builds
are unsigned by default.

## Pins

When updating a pin:

1. Download the new source,
2. compute `sha256sum`,
3. update `pins.json`,
4. update the version/notes in this file or `docs/release.md` if the source
   changed,
5. run a release build to confirm the checksum gate passes.

Never add a runtime download or updater to any installer script.
