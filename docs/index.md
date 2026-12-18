# Documentation

Offline documentation for my-pdf-utils, the offline PDF utility suite. Every
page here ships inside the installers; nothing requires a network connection.

## Getting started

| Guide | What it covers |
| --- | --- |
| [Install, uninstall and upgrade](install.md) | Windows, macOS and Linux packages, portable use, bundled assets, admin steps |
| [User guide](user-guide.md) | The GUI workspaces and the main workflows end to end |
| [CLI reference](cli.md) | All 26 verbs, global flags, exit codes, JSON output and examples |
| [Supported platforms](platforms.md) | Operating systems, architectures and runtime requirements |
| [Updating](updating.md) | Manual update procedure (there is no auto-updater) |
| [Printing and scanning](printing-scanning.md) | Virtual printer and scanner setup, permissions and troubleshooting |

## Trust and policy

| Document | What it covers |
| --- | --- |
| [Privacy and offline statement](privacy.md) | No accounts, telemetry, auto-updates or network calls; local data locations |
| [Limitations](limitations.md) | Known functional limits and pending features, honestly listed |
| [Accessibility](accessibility.md) | Current accessibility support and how to report barriers |
| [Performance and memory](performance.md) | Reference-class budgets, memory model and measurement conditions |
| [Release process](release.md) | Versioning, packaging, reproducible builds and signing hooks |
| [Verification toolkit](verification.md) | Automated QA harnesses, CI matrix and manual release gates |

## Feature guides

| Guide | Area |
| --- | --- |
| [Forms](forms.md) | AcroForm inspect/fill/export/import/flatten and field authoring |
| [Compare](compare.md) | Visual PDF comparison, tolerances and reports |
| [Insert tools](insert.md) | Watermarks, headers/footers, page numbers, page/image/link insertion, flatten |
| [Compression](compress.md) | Size/quality profiles and what is preserved |
| [Redaction](redact.md) | True content removal, its security model and confirmation rules |
| [Annotations](annotations.md) | Standard annotations, inventory, export and whiteout |
| [In-place editing](edit.md) | Object-level editing, page geometry, fonts, undo/redo and save semantics |
| [Encryption and permissions](encryption.md) | AES-256 protection, permission bits and password handling |
| [Signing and verification](signing.md) | Local PAdES signing, certificate stores and verification statuses |
| [Batch processing](batch.md) | Queue one operation over many documents with reports and cancellation |
| [OCR](ocr.md) | Offline OCR, searchable PDFs, language packs and the word-recall gate |
| [Create](create.md) | Images to PDF and scanner capture, optionally with OCR |
| [Convert](convert.md) | PDF to editable documents, text, page images or archival-style PDF/A, with fidelity limits |
| [Reader](reader.md) | PDF, ePub and CBZ/CBR viewing, navigation and format limits |
| [Automation](automation.md) | Running the CLI from scripts and scheduling |
| [Architecture](architecture.md) | Crate map, dependency direction and registration seams |

## Project documents

- [README](../README.md) - overview, build and run instructions
- [Contributing](../CONTRIBUTING.md) - setup, tests, branch workflow, DCO and dual-license policy
- [Security policy](../SECURITY.md) - private vulnerability reporting
- [Changelog](../CHANGELOG.md) - release history
- [Packaging](../packaging/README.md) - installer assets, pinned helper data and reproducible builds

## Command-line contract

The full CLI contract (per-verb flags, JSON schemas, output-safety rules and
password handling) lives with the frontend crate:
[`crates/mpdfu-cli/README.md`](../crates/mpdfu-cli/README.md). Committed JSON
schemas are under `crates/mpdfu-cli/schemas/`.
