# Bundled OCR helper notices

The installers bundle an open-source OCR helper executable and English
language data so OCR works offline out of the box.

## Tesseract OCR

- Project: Tesseract OCR <https://github.com/tesseract-ocr/tesseract>
- Version: 5.4.0 (Windows build), or the version recorded in the package's
  `build-info.json`/`helper-manifest.json` for macOS and Linux builds.
- License: Apache License 2.0. The full license text is shipped as
  `LICENSE-APACHE` in this directory.

## tessdata_fast language data

- Project: tessdata_fast <https://github.com/tesseract-ocr/tessdata_fast>
- Release: 4.1.0
- Files: `eng.traineddata` (English) and `osd.traineddata` (orientation and
  script detection).
- License: Apache License 2.0. The full license text is shipped as
  `LICENSE-APACHE` in this directory.
- Additional languages are not bundled; install local packs with
  `mpdfu langpack install --dir <DIR>`.

Both projects are independent open-source projects, not affiliated with
my-pdf-utils. They are invoked as separate local processes with explicit
arguments; no network access is involved.
