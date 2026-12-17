# Redaction deep-scan harness

`redaction_scan.py` is a reusable, offline verifier for the `redact` verb.
It builds a sentinel fixture locally, runs the real CLI, and scans the output
for residual content. No binary fixtures or third-party documents are
committed, and no network access is used.

```sh
python tools/verify/redaction/redaction_scan.py --out <TMP_DIR> [--cli PATH] \
    [--sentinel TOKEN] [--build]
```

- `--out` must be a disposable directory; the harness writes
  `sentinel.pdf` and `redacted.pdf` there and reports one `PASS`/`FAIL` line
  per check.
- `--cli` selects the `mpdfu` binary (default:
  `target/debug/mpdfu`). `--build` runs `cargo build -q -p mpdfu-cli` first
  when the binary is missing.
- `--sentinel` overrides the default unique token. An independent
  `KEEP_OUTSIDE_4B1D92` token is planted on page 2.

## What the fixture plants

| Structure | Location |
| --- | --- |
| Body text | Page 1, inside the target rectangle |
| Visible text | Page 1, outside the target rectangle (expected to remain searchable) |
| Hidden text / OCG layer | Page 1 optional-content group and `BDC`/`EMC` operators |
| Image stream | Page 1 image `XObject`, uncompressed bytes |
| Annotation contents | Page 1 text annotation |
| Attachment | Catalog `Names`/`EmbeddedFiles` payload |
| Metadata | Information dictionary custom key and XMP stream |
| Incremental history | Appended revision with a `/LegacyRevision` entry |

## What is checked

- The fixture itself contains the sentinel in every view (so the scan is
  not vacuous).
- The output contains **zero** occurrences of the targeted sentinel in raw
  bytes, object/stream bodies (including Flate-decompressed streams), and
  extracted literal text.
- A distinct sentinel on the same page *outside* the rectangle remains in
  the reconstructed literal text layer (searchable).
- The untouched page keeps its own text.
- The output reopens as a two-page document.

Visual confirmation of opaque black boxes, removal of redaction marks, and
the whiteout hook is covered by the Rust tests in
`crates/mpdfu-editing/tests/redaction.rs`, which rasterise the output and
inspect pixels. The Python harness deliberately stays dependency-free;
neither tool weakens the other.
