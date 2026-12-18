# Limitations

This build is a **pre-1.0 technical preview**. It is useful and honest about
what it does, but it is not a v1.0 feature-complete release. This page lists
the known limits; each feature guide has the details.

## Unsupported or constrained

| Area | Status |
| --- | --- |
| PDF conversion suite (`convert`) | Implemented as best-effort extraction and re-creation. Complex columns, charts, equations, shapes and font substitution can lose fidelity. PDF/A output is rasterized and loses vector/tag structure and reliable searchability; conformance is checker-verified on the committed corpus, but no certification is claimed. See [convert.md](convert.md). Image-to-PDF creation (`image2pdf`) and scanning (`scan`) are also implemented. |
| CBR comic reading | Supported for unprotected RAR4/RAR5 comics through a local bsdtar/libarchive helper. Windows/macOS use the system tar; Linux packages bundle bsdtar. Protected/encrypted archives are refused. |
| PostScript input to the virtual printer | Rejected with a diagnostic. There is no PostScript interpreter; print to PDF from the application instead. |
| OCR languages beyond English | Not bundled. English and orientation data ship with the packages; other languages must be installed from local packs (`mpdfu langpack install`). |
| Hardware scanner/printer validation | Manual gate. Adapters and scripts are implemented and dry-run tested, but real devices are not part of CI. Run the checklists in [tools/print/README.md](../tools/print/README.md) and [tools/create/README.md](../tools/create/README.md). |
| Code signing / notarization | Optional and not enabled for these builds. Windows SmartScreen and macOS Gatekeeper will warn. |
| macOS OCR helper architecture | The app and CLI are universal, but the bundled OCR helper comes from Homebrew for the runner architecture. On the other architecture, OCR may need Rosetta or a local helper install. |
| Transitive OCR helper libraries | The notices cover the Tesseract project and tessdata. The Windows helper redistribution also carries Tesseract's own runtime DLL dependencies; a complete transitive DLL license inventory is a release follow-up. |

## Feature limits

- **Conversion** ([convert.md](convert.md)): text targets decode simple-font
  WinAnsi (Latin-1 accents, en/em dashes, curly quotes, `€`); encodings without
  a `ToUnicode` map can still show replacement characters. Tables, lists and
  page order are structural approximations, not layout copies. PDF/A is
  raster-only: zero failed checker rules are recorded for all three profiles
  on the corpus, but the invisible standard-font text layer is not embedded
  and is not a guarantee of searchability in every reader.
- **OCR** ([ocr.md](ocr.md)): best effort for non-English text, handwriting,
  unusual layouts, low-resolution scans and large skew. Text-layer alignment is
  approximate. Only small angles are deskewed; a sideways page without
  orientation data is skipped rather than filled with bad words. Recall is
  measured by the English word-recall gate.
- **Editing** ([edit.md](edit.md)): object-level, in-place editing only. There
  is no automatic text reflow or paragraph re-layout; replacing a long text run
  can overflow its original box. Some embedded fonts cannot be reused and are
  substituted with a notice. Scanned pages are images, not editable text.
- **Compare** ([compare.md](compare.md)): visual comparison with tolerances
  for anti-aliasing and rendering noise. It is not a semantic or text diff and
  can report layout shifts as many regions.
- **Compression** ([compress.md](compress.md)): profiles trade size for
  quality by downsampling images. Vector-only documents can get larger; the
  honest size delta is always reported.
- **Redaction** ([redact.md](redact.md)): redacted areas are rasterised, so
  their text is no longer searchable. It is destructive by design and requires
  confirmation. Always verify the output before sharing.
- **Annotations** ([annotations.md](annotations.md)): best-effort text
  anchoring for markup when the page text is ambiguous or scanned.
- **Forms** ([forms.md](forms.md)): AcroForm only; XFA forms are reported but
  not authored. Push buttons carry actions rather than values.
- **Encryption** ([encryption.md](encryption.md)): AES-256 output. Permission
  bits are advisory once a document is opened with the owner password; many
  viewers choose to ignore restrictions, so permissions are not a security
  boundary. There is no password cracking or recovery.
- **Signing** ([signing.md](signing.md)): local PAdES Baseline B only. No
  hardware tokens, remote timestamp authority, online certificate status,
  revocation checking or long-term validation (LTV). Trust is decided by the
  anchors you supply.
- **Reader** ([reader.md](reader.md)): fixed-layout PDF and comic pages,
  reflowed ePub text. CBR comics use a local bsdtar/libarchive helper;
  protected containers are rejected. Printing comics is not supported.
- **Batch** ([batch.md](batch.md)): one operation per queue; unsupported
  operations are reported per item (exit `7`). Explicit `--out`/`--data-out`
  tokens are refused inside templates so writes stay in the staging area.
- **Page tools**: page ranges are 1-based; repeated pages are rejected where
  an output cannot represent them. See the
  [CLI contract](../crates/mpdfu-cli/README.md).

## Platform limits

- **Windows**: x64 only. The installer needs administrator rights for the
  per-machine install and `PATH` entry. Inbox printer drivers only; a second
  queue on the same inbox driver can be refused by the OS.
- **macOS**: universal app binaries (Apple silicon + Intel), minimum macOS 11.
  Unsigned/not notarized. The OCR helper architecture caveat above applies.
- **Linux**: x86_64, built on a current Ubuntu LTS runner with its glibc.
  Very old distributions may need a source build. The GUI needs an
  OpenGL-capable X11 or Wayland session; the CLI works headless. Offline runtime
  checks use an unprivileged network namespace when the host allows it; where
  it does not, they fall back to dead-end proxy variables (soft isolation) and
  the hard egress guarantee stays a manual gate. Windows uses outbound firewall
  rules and macOS a sandbox profile for the hard block.

## Accessibility

Automated checks (contrast, scaling, labels, focus behaviour) pass, but the
keyboard/screen-reader manual audit is a release gate that has not been signed
off. See [accessibility.md](accessibility.md).

## Documentation and verification gaps

- Package install/uninstall smokes run on the CI runners: the Windows installer
  and portable ZIP, the macOS DMG, the Linux AppImage and `.deb`, and the `.rpm`
  inside a clean Fedora container. These are container/runner checks, not full
  clean-VM or real-hardware installs, so the manual clean-VM matrix (upgrade
  paths, desktop integration, printer setup) remains an open release gate.
- The Linux offline runtime audit uses soft isolation (dead-end proxy
  variables) when unprivileged network namespaces are unavailable; the hard
  block is only proven on hosts that allow the namespace. Packet-capture
  evidence of zero product-originated connections remains a manual gate.
- Some manual hardware and platform gates remain: real printer/scanner devices,
  a full GUI egress capture, a screen-reader audit, and the release-mode
  benchmark on reference hardware ([verification.md](verification.md)).
- The GUI has Help entries for shortcuts, privacy and About, but no in-app
  browser for the offline docs; the docs are installed alongside the app and
  linked from the Start Menu on Windows. See [install.md](install.md) for the
  location on each platform.

## What is verified

The Rust workspace test suite, clippy with warnings denied, formatting,
`cargo deny`, offline source audit, CLI contract/help checks, SBOM/license
audit, docs link checks and package content audits run in CI. Installer smoke
tests (install, launch, OCR, reinstall, uninstall) run in the release workflow
on Windows (installer and portable ZIP), macOS and Linux (AppImage, `.deb`, and
the `.rpm` in a Fedora container). Manual gates are listed above and in
[verification.md](verification.md).
