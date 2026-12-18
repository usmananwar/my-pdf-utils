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

### Known limitations

- PDF conversion is best-effort: complex layout can degrade, and PDF/A
  conformance is not claimed without an independent checker. See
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
