# Fixture generators

Small, original PDF fixtures are generated at test time; no binary
sample files (and no third-party documents) are committed.

- The Rust acceptance tests build their fixtures with the builder in
  `crates/mpdfu-engine/tests/common/mod.rs` (versions, geometry,
  outlines, annotations, forms, images, attachments, signatures,
  tagged flags, incremental revisions, a linearization dictionary,
  encrypted variants, and malformed truncations).
- `generate_fixtures.py` in this directory is an independent,
  standard-library-only generator written from the PDF specification.
  It writes `basic.pdf` and an RC4-128 encrypted sample
  (`encrypted-rc4.pdf`, standard security handler V2/R3) to a scratch
  directory for manual interoperability checks. The fixture passwords
  are documented in the script header and printed when it runs; they
  are test-only credentials for generated samples.

Run it from the repository root:

```sh
python tools/fixtures/generate_fixtures.py ./fixtures-out
cargo run -p mpdfu-engine --example inspect -- ./fixtures-out/encrypted-rc4.pdf --password user-secret-value
```
