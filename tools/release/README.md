# Release tooling

Build-time helpers used by [`packaging/`](../../packaging/README.md) and the
release workflow. They are never shipped and perform no network access at
install or run time (only `fetch_ocr_assets.py` downloads pinned sources, at
build time).

| Script | Purpose |
| --- | --- |
| `fetch_ocr_assets.py` | Download pinned Tesseract (Windows) and tessdata_fast files, verify SHA-256, stage only the needed helper/config/data files. |
| `stage_common.py` | Copy offline docs (plus the reference files they link to), README, licenses, notices, SBOM, `VERSION.txt` and `build-info.json` into a package tree. |
| `make_notices.py` | Generate grouped third-party license texts from Cargo metadata plus the OCR attribution. |
| `generate_checksums.py` | Sorted SHA-256 checksums and a JSON manifest for release artifacts. |
| `make_release_notes.py` | Render `packaging/release-notes-template.md` with version, commit, SBOM digest and checksums. |
| `audit_package.py` | Verify required package contents, executable bits, SBOM/notices, OCR data plausibility, offline doc links, and the absence of downloader/updater commands in shipped scripts. |

Usage examples are in each script's docstring and in
[`docs/release.md`](../../docs/release.md). Python 3.11+ and the standard
library are enough.
