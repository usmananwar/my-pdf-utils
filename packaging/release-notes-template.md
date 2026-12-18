# my-pdf-utils {{VERSION}} — technical preview

- Tag: `{{TAG}}`
- Commit: `{{COMMIT}}`
- Date: {{DATE}}

This is a **pre-1.0 technical preview**, not a v1.0 feature-complete release.
The packages contain the current build of the GUI (`my-pdf-utils`), the CLI
(`mpdfu`), the headless printer helper, an open-source OCR helper with English
and orientation data, the virtual-printer assets, offline documentation,
license texts, third-party notices and an SPDX inventory.

## What is included

- GUI and CLI binaries for Windows x64, macOS (universal app binaries) and
  Linux x86_64, plus the headless `mpdfu-printer` helper.
- Bundled OCR helper (Tesseract OCR) with `eng` and `osd` data from
  tessdata_fast. Additional languages are installed locally with
  `mpdfu langpack install --dir <DIR>`.
- Virtual-printer install/uninstall scripts (Windows PowerShell and CUPS).
- Offline documentation: install guide, user guide, CLI reference, limitation
  notes, privacy/offline statement, accessibility statement, supported
  platforms and manual-update instructions.
- `LICENSE-MIT`, `LICENSE-APACHE`, `THIRD-PARTY-NOTICES.md` and
  `spdx-inventory.json`.
- {{SBOM_SUMMARY}}

## Artifacts

| Platform | Artifact | Install |
| --- | --- | --- |
| Windows x64 | `my-pdf-utils-{{VERSION}}-windows-x64-setup.exe`, portable ZIP | Run the setup; per-machine install, Start Menu shortcut, uninstall from Settings |
| macOS universal | `my-pdf-utils-{{VERSION}}-macos-universal.dmg` | Open the DMG, drag the app to Applications |
| Linux x86_64 | `.AppImage`, `.deb`, `.rpm` | AppImage: make executable and run; deb/rpm: install with your package manager |

All installers are offline: they never download anything, create no accounts,
send no telemetry, and the product has no auto-updater. Updates are manual
(install a newer package over the old one; see `docs/updating.md`).

Unsigned builds: Windows SmartScreen and macOS Gatekeeper will warn. Windows:
"More info → Run anyway". macOS: right-click the app → Open, or allow it in
System Settings → Privacy & Security. Linux packages are not repository-signed.

## Known limitations in this preview

- Conversion is best-effort extraction and re-creation, not a visual copy:
  complex layout, charts, equations, forms and annotations are not preserved,
  and PDF/A output is rasterized and not certified. See `docs/convert.md`.
- CBR comics need a local bsdtar/libarchive helper (system tar on Windows and
  macOS, bundled bsdtar in the Linux packages); protected comic archives are
  refused.
- Scanner and printer hardware paths are implemented but require the manual
  hardware validation matrix; no physical device is part of CI.
- Code signing and macOS notarization are optional hooks, not enabled for
  these builds.
- OCR is best-effort for non-English languages, handwriting, complex layouts
  and large skew; only English data is bundled.
- Editing is object-level: no automatic text reflow, and some fonts or scanned
  pages cannot be edited as text.
- Signing is local PAdES Baseline B only: no hardware tokens, remote
  timestamps, online revocation or LTV.
- The macOS OCR helper comes from Homebrew for the runner architecture; the
  app and CLI binaries are universal, but OCR on the other architecture may
  need Rosetta or a local helper install.
- Install/uninstall smokes run on the release runners (Windows installer and
  portable ZIP, macOS DMG, Linux AppImage/`.deb`, and the `.rpm` in a Fedora
  container), not on full clean VMs. Clean-VM, hardware, desktop-integration
  and accessibility gates remain manual.
- Linux offline runtime checks use a network namespace when available and soft
  isolation (dead-end proxy variables) otherwise; the hard egress block is a
  manual gate there. Windows and macOS use a firewall block or sandbox profile.

See `docs/limitations.md` in the package for the full list and links to each
feature guide.

## Checksums

```text
{{CHECKSUMS}}
```

Verify a download with `sha256sum -c SHA256SUMS` (Linux/macOS) or
`Get-FileHash` (Windows).
