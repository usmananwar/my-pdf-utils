# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
semantic versioning once it reaches 1.0; pre-1.0 releases are technical
previews.

## [Unreleased]

### Added

- Packaging and release engineering: Windows installer and portable ZIP,
  macOS universal DMG, Linux AppImage/.deb/.rpm, release workflow with
  least-privilege permissions and draft prereleases.
- Bundled OCR helper and English/orientation data with license notices and
  pinned SHA-256 values.
- SBOM (SPDX-style inventory), third-party notices bundle, artifact checksums
  and per-package content audits.
- Offline documentation set: install/uninstall/upgrade, user guide, CLI
  reference, limitations, privacy, accessibility, supported platforms, manual
  updates, printing/scanning and release process.
- Public governance documents: `CONTRIBUTING.md` (DCO, dual-license policy)
  and `SECURITY.md` (private vulnerability reporting).
- Reproducible CLI rebuild check in the release workflow.
- PDF conversion (`convert`) to DOCX, XLSX, PPTX, HTML, RTF, TXT, page images
  and PDF/A-style output, with a GUI workspace, local OCR routing and a
  corpus-tested fidelity harness.
- Headless AccessKit name/role/state/focus tests for every GUI screen and
  workspace, the shell menu/navigation/tabs, command palette, file picker and
  modal dialogs, a shared accessibility test harness, and archived audit and
  benchmark evidence (`tools/verify/`).
- CPU-pinned hardening benchmark harness with on-demand 500 MB / 2,000-page /
  4,000-page / scanned envelopes, measured v1.0 budget ledger, engine
  first-page/search hooks and working-set sampling.

### Fixed

- Every interactive control in the GUI now exposes a programmatic accessible
  name (including row-unique names for repeated inputs, combos, spins, sliders
  and dialog controls) while keeping its AccessKit role, value and placeholder;
  previously empty text fields were nameless to assistive technology.
- Accessibility audit wording corrected: 8 registered screens (not 25) and
  about 25 workspace/tab/mode states, with shell/palette/picker/dialog test
  evidence replacing earlier unsupported claims. Denied `Expanded` assertions
  are no longer claimed (egui 0.32 does not publish that AccessKit state).
- Size-based page splitting no longer clones and serialises the entire input
  once per page; weights are estimated from page content streams, which keeps
  a 500 MB split linear in page count and inside its v1.0 time budget.
- PDF/A conversion prepares pages concurrently (bounded by available cores)
  while keeping object numbering, page order and `/ID` deterministic, bringing
  a 2,000-page conversion inside its v1.0 time budget on the measured host.
- PDF/A generation now writes a deterministic trailer `/ID` for all profiles
  and uses PDF 1.4 with a classic xref table for PDF/A-1b. The archive keeps
  the raster page image, sRGB output intent and `pdfaid` identifier, with an
  independent zero-violation checker result recorded for 1b/2b/3b.
- The conversion fidelity harness parses real converter JSON (`compliant`,
  `jobEndStatus`, `ruleStatus`/`failedRules`) instead of a text regex that
  scored failing reports as zero; checker errors and violations are FAIL, and
  a self-test proves detection on a deliberately nonconforming PDF.
- Simple-font text is decoded as WinAnsi (CP1252) during extraction, so
  accented Latin text, en/em dashes, curly quotes and `€` survive TXT, HTML,
  RTF, DOCX, XLSX and PPTX; undefined bytes keep a safe fallback.
- Scanned OCR is gated at >= 0.95 recall for both TXT and DOCX, the 20-file
  batch evidence uses three genuinely different page ranges, the image rubric
  is tied to source resolution and edge detail with failure cases, and DOCX
  output declares a real `ListParagraph` style.
- The GUI Convert form emits OCR flags only when OCR is enabled, making the
  CLI/GUI equivalence seam hold with OCR off and on; an explicit output equal
  to the input is now a documented exit-2 usage error with the input intact.

### Known limitations

- PDF conversion is best-effort: complex layout can degrade, and PDF/A is
  raster-only (vector/tag structure and reliable searchability are not kept).
  Conformance is checker-verified on the corpus, not certified. See
  [docs/convert.md](docs/convert.md).
- Scanner/printer hardware validation remains manual.
- Code signing/notarization is optional and not enabled for these builds.
- The macOS OCR helper is single-architecture while the app binaries are
  universal.

## [0.1.0] - 2026-12-17

Technical preview. First packaged build of the implemented suite: page tools,
forms, visual compare, compression/redaction, annotations, insert tools,
AES-256 encryption and permissions, local PAdES signing/verification, batch,
offline OCR, Create (image-to-PDF, OCR-assisted creation, scanner adapters),
in-place editing, the Reader (PDF/ePub/CBZ/CBR via a local archive helper), and
the QA toolkit.
