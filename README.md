# my-pdf-utils

`my-pdf-utils` is an offline, local-first, free and open-source PDF utility suite for Windows, macOS, and Linux. The project is written in Rust and provides a desktop GUI as well as a scriptable CLI.

## Status

**Technical preview (0.1.0).** The Rust workspace is packaged for Windows, macOS
and Linux: offline installers bundle the GUI (`my-pdf-utils`), the CLI
(`mpdfu`), the print helper, an open-source OCR helper with English data,
virtual-printer assets, documentation, license texts, third-party notices and an
SBOM. This is not v1.0 feature parity yet: complex layout and PDF/A
conformance are best-effort (see [docs/convert.md](docs/convert.md)),
scanner/printer hardware validation is manual, and code signing is not enabled. See [docs/limitations.md](docs/limitations.md).

The page-tools, forms, and editing domains have working implementations (page operations, interactive form tools, visual PDF comparison, and the Insert tools), the security domain implements AES-256 encryption, permission management, and offline PAdES signing with certificate management and verification, the batch domain runs one non-interactive operation over many documents with local reports, cancellation, and atomic outputs, the reader domain views PDF, ePub, CBZ, and CBR comic documents offline with navigation, search, links, thumbnails, printing, and session restore (CBR through a separate bsdtar/libarchive helper), and the conversion suite's `convert` verb produces Office, HTML, RTF, TXT, image and PDF/A-style outputs with a corpus-tested fidelity harness. See [docs/architecture.md](docs/architecture.md) for the crate map, dependency direction, and how feature domains plug into the CLI and GUI, [docs/reader.md](docs/reader.md) for the reader guide and its honest format limits, [docs/forms.md](docs/forms.md) for the interactive form guide, [docs/compare.md](docs/compare.md) for the visual PDF comparison guide, [docs/insert.md](docs/insert.md) for the watermark/header-footer/page-number/content-insertion/flatten guide, [docs/edit.md](docs/edit.md) for the in-place editing workspace (objects, fonts, page geometry, undo/redo, and save semantics), [docs/compress.md](docs/compress.md) and [docs/redact.md](docs/redact.md) for the compression profiles and true-redaction security model, [docs/annotations.md](docs/annotations.md) for the standard annotation tools, inventory, and whiteout semantics, [docs/encryption.md](docs/encryption.md) for the encryption and permissions guide, and [docs/signing.md](docs/signing.md) for the certificate, signing, and verification guide, [docs/batch.md](docs/batch.md) for the CLI/GUI batch queue, argument templates, reports, and fault-safety rules, and [docs/ocr.md](docs/ocr.md) for offline OCR, searchable PDFs, local language packs, deskew, and the word-recall gate, and [docs/create.md](docs/create.md) for image-to-PDF and scanner creation with optional OCR, including the manual hardware checklist in [tools/create/README.md](tools/create/README.md), and [docs/convert.md](docs/convert.md) for PDF conversion, its measured fidelity corpus and honest limitation notes, including [tools/verify/convert/README.md](tools/verify/convert/README.md).

## Documentation

Start at [docs/index.md](docs/index.md): [install/uninstall/upgrade](docs/install.md),
[user guide](docs/user-guide.md), [CLI reference](docs/cli.md),
[PDF conversion](docs/convert.md), [limitations](docs/limitations.md), [privacy/offline statement](docs/privacy.md),
[accessibility](docs/accessibility.md), [supported platforms](docs/platforms.md),
[manual updates](docs/updating.md), [printing/scanning](docs/printing-scanning.md),
and the [release process](docs/release.md).

## Contributing and security

- [CONTRIBUTING.md](CONTRIBUTING.md) - setup, tests, branch workflow, DCO
  sign-off and the inbound MIT OR Apache-2.0 dual-license policy.
- [SECURITY.md](SECURITY.md) - private vulnerability reporting via GitHub
  advisories.
- [CHANGELOG.md](CHANGELOG.md) - release history.
- [packaging/README.md](packaging/README.md) - installer assets, pinned OCR
  helper/data and reproducible release builds.

## Workspace overview

The dependency direction is strict and acyclic â€” frontends depend on feature domains, domains depend on the shared document engine, and the engine depends on the runtime/safety layer:

- `mpdfu-runtime` â€” errors, config/logging/atomic-I/O/key-store APIs, registration types
- `mpdfu-engine` â€” shared document engine interface
- `mpdfu-pages`, `mpdfu-editing`, `mpdfu-conversion`, `mpdfu-ocr`, `mpdfu-forms`, `mpdfu-security`, `mpdfu-batch`, `mpdfu-reader` â€” implemented feature domains; the CLI grammar and contract suite discover their verbs at run time
- `mpdfu-cli` â€” CLI frontend, binary `mpdfu`
- `mpdfu-gui` â€” GUI frontend, binary `my-pdf-utils` (egui/eframe shell)

## Build and test

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.88.0); rustup installs it automatically.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace
```

On Linux, building the GUI additionally needs the usual windowing/GL development libraries (`pkg-config`, `libwayland-dev`, `libxkbcommon-dev`, `libx11-dev`, `libgl1-mesa-dev`, `libegl1-mesa-dev`).

The shared verification harnesses (fixtures, contract/offline/security suites, benchmarks, accessibility and SBOM audits) are documented in [docs/verification.md](docs/verification.md).

## Run

```sh
# CLI (exit 0, prints version / help listing the registered verbs)
cargo run -p mpdfu-cli -- --version
cargo run -p mpdfu-cli -- --help

# GUI shell window
cargo run -p mpdfu-gui

# GUI headless smoke path (validates startup, exits 0, no display needed)
cargo run -p mpdfu-gui -- --smoke-exit
```

After a build, the binaries are also available directly as `target/debug/mpdfu` and `target/debug/my-pdf-utils` (with `.exe` on Windows).

## License

The project is dual-licensed under the MIT License or the Apache License, Version 2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
