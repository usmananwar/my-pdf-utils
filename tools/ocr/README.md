# Local OCR helper assets

The product does not bundle a compiled helper in this repository. It locates
a locally installed open-source OCR helper at runtime and reads language
data from a local directory. Packaging (a later feature) consumes these
notes to include the helper and English data in offline installers.

## Helper

- Program: Tesseract OCR 5.4.0 (Apache-2.0).
- Windows build: UB Mannheim `tesseract-ocr-w64-setup-5.4.0.20240606.exe`.
  Installer SHA-256:
  `C885FFF6998E0608BA4BB8AB51436E1C6775C2BAFC2559A19B423E18678B60C9`.
  `tesseract.exe` SHA-256:
  `BABB405F4366B480D02CD8FF2BAC8D497170F6C1711CE6F3D5D8BF0FB7FA6ED9`.
  The installer can be unpacked with 7-Zip into a user-writable directory
  instead of being installed system-wide; no administrator rights are needed.
- Data: `eng.traineddata` and optional `osd.traineddata` from the official
  `tessdata_fast` models (Apache-2.0). These are installed next to the helper
  under `tessdata/` (or pointed to with `TESSDATA_PREFIX`). `osd.traineddata`
  is required for orientation detection (`--orientation` `auto`/`on`): without
  it, rotated pages are not detected and are left uncorrected.
- Licenses: the helper's Apache-2.0 `LICENSE` and the traineddata license
  must be shipped with any installer that bundles them.

No helper binary or traineddata file is committed here. Tests and CI locate
a system helper (`MPDFU_TESSERACT` or `PATH`) plus a local tessdata directory
(`TESSDATA_PREFIX` or a standard system path).

## Offline installation notes for packagers

1. Install/unpack the helper into the application's helper directory.
2. Place `eng.traineddata` (and optionally `osd.traineddata`) in a sibling
   `tessdata/` directory, keeping the upstream license notices.
3. Configure the product to start the helper by absolute path with explicit
   argv; never construct a command string from user input.
4. Leave `MPDFU_CONFIG_DIR` at its per-user default so language packs added
   with `mpdfu langpack install` survive upgrades.
5. Verify the helper with `--version` and record its SHA-256 for the
   `--helper-sha256` integrity check.
