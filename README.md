# my-pdf-utils

`my-pdf-utils` is an offline, local-first, free and open-source PDF utility suite for Windows, macOS, and Linux. The project is written in Rust and provides a desktop GUI as well as a scriptable CLI.

## Status

The Rust workspace is bootstrapped: crate boundaries, registration seams, CI, and dependency policy are in place. The page-tools, forms, and editing domains have working implementations (page operations, interactive form tools, visual PDF comparison, and the Insert tools), the security domain implements AES-256 encryption, permission management, and offline PAdES signing with certificate management and verification, the batch domain runs one non-interactive operation over many documents with local reports, cancellation, and atomic outputs, the reader domain views PDF, ePub, CBZ, and CBR comic documents offline with navigation, search, links, thumbnails, printing, and session restore (CBR through a separate bsdtar/libarchive helper), the conversion domain converts PDFs to Office formats, HTML, RTF, TXT, images and PDF/A-style output with a corpus-tested fidelity harness, while the remaining feature domains are still stubs that report "not implemented yet" instead of failing. See [docs/architecture.md](docs/architecture.md) for the crate map, dependency direction, and how feature domains plug into the CLI and GUI, [docs/reader.md](docs/reader.md) for the reader guide and its honest format limits, [docs/forms.md](docs/forms.md) for the interactive form guide, [docs/compare.md](docs/compare.md) for the visual PDF comparison guide, [docs/insert.md](docs/insert.md) for the watermark/header-footer/page-number/content-insertion/flatten guide, [docs/edit.md](docs/edit.md) for the in-place editing workspace (objects, fonts, page geometry, undo/redo, and save semantics), [docs/compress.md](docs/compress.md) and [docs/redact.md](docs/redact.md) for the compression profiles and true-redaction security model, [docs/annotations.md](docs/annotations.md) for the standard annotation tools, inventory, and whiteout semantics, [docs/encryption.md](docs/encryption.md) for the encryption and permissions guide, and [docs/signing.md](docs/signing.md) for the certificate, signing, and verification guide, [docs/batch.md](docs/batch.md) for the CLI/GUI batch queue, argument templates, reports, and fault-safety rules, and [docs/ocr.md](docs/ocr.md) for offline OCR, searchable PDFs, local language packs, deskew, and the word-recall gate, and [docs/create.md](docs/create.md) for image-to-PDF and scanner creation with optional OCR, including the manual hardware checklist in [tools/create/README.md](tools/create/README.md), and [docs/convert.md](docs/convert.md) for PDF conversion, its measured fidelity corpus and honest limitation notes, including [tools/verify/convert/README.md](tools/verify/convert/README.md).

## Workspace overview

The dependency direction is strict and acyclic — frontends depend on feature domains, domains depend on the shared document engine, and the engine depends on the runtime/safety layer:

- `mpdfu-runtime` — errors, config/logging/atomic-I/O/key-store APIs, registration types
- `mpdfu-engine` — shared document engine interface
- `mpdfu-pages`, `mpdfu-editing`, `mpdfu-conversion`, `mpdfu-ocr`, `mpdfu-forms`, `mpdfu-security`, `mpdfu-batch`, `mpdfu-reader` — feature domains (implemented where their issues have landed, stubs otherwise)
- `mpdfu-cli` — CLI frontend, binary `mpdfu`
- `mpdfu-gui` — GUI frontend, binary `my-pdf-utils` (egui/eframe shell)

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
