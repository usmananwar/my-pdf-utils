# Compression profiles

`my-pdf-utils` can reduce a PDF's size with one of four profiles. Everything
runs on your computer: documents are opened locally, no image is uploaded,
and there is no network access at any point.

The implementation lives in `mpdfu-engine` (PDF reading/writing and image
re-encoding) and `mpdfu-editing` (the job both frontends share). The CLI verb
is `compress`; the desktop app exposes a **Compress** workspace on the
**Edit & Redact** screen.

## Where to find it

- **Desktop app:** open **Edit & Redact**, switch the workspace selector to
  **Compress**, choose a profile, inspect the projected size and page
  preview, then press **Compress**.
- **Command line:** `mpdfu compress <INPUT> [--profile ...] [--out <PATH>]`
  (see the [CLI contract](../crates/mpdfu-cli/README.md) for global flags).

## Profiles

| Profile | Image handling | Intended use |
| --- | --- | --- |
| `screen` | Embedded raster images are capped at **150 dpi** and re-encoded as JPEG at quality **60**. | Small files for screens. |
| `ebook` | Images capped at **300 dpi**, JPEG quality **78**. | On-screen reading; the default in the GUI. |
| `printer` | **Lossless:** no image is downsampled or re-encoded. Only redundant streams are compressed and unreferenced objects are removed. | Near-lossless output for printing. |
| `custom` | An explicit image dpi cap (**24–1200**) and JPEG quality (**10–100**). Both are required. | Tuning a specific size/quality trade-off. |

The DPI cap is applied assuming an image spans the width and height of the
page that draws it: an image is downsampled only when it exceeds
`page_width_points × dpi / 72` (or the equivalent height). Smaller images
keep their resolution.

Supported image inputs are 8-bit `DeviceGray`, `DeviceRGB`, `ICCBased` with
`N` 1 or 3, JPEG (`DCTDecode`) data with a supported colour space, and raw
or Flate/LZW/ASCII85-decoded image streams with no `/Filter` at all. An
image whose codec cannot be decoded (JPX, JBIG2, CCITT fax), whose colour
space is CMYK, `ICCBased` with `N` other than 1 or 3, indexed, separation,
device-N or a calibration space, or whose data cannot be reinterpreted as
RGB without changing colour is **left unchanged** and listed in the
operation's warnings. Images with a soft mask (`/SMask`) are also left
unchanged and reported, so transparency is never silently lost.

`printer` never changes image dimensions or pixel data. Other streams are
losslessly recompressed in every profile, and objects no longer reachable
from the document trailer are removed.

### What is preserved

Page count and page geometry never change. Text (and therefore search and
copy), vector art, outlines/bookmarks, form fields, annotations, metadata
and attachments are left in place. A profile reports any unavoidable change
in the `warnings` list; none of the profiles silently drops these features.
For a password-protected input the saved copy is **not** encrypted and the
result warns about it.

A document containing only vector/text content may not get smaller: the
profile reports the honest byte delta, which can be slightly positive
because a fresh serialisation can be a few bytes larger. No reduction is
fabricated.

## Quality rubric

The Ebook acceptance target is **4/5 or better** on text pages, measured as
a PSNR-like render comparison. Both the source and the compressed document
are rendered at the same DPI into RGBA8 buffers, and the mean squared error
over the RGB channels is converted to `PSNR = 10·log10(255²/MSE)`:

| Score | PSNR |
| --- | --- |
| 5 | ≥ 40 dB (visually identical) |
| 4 | ≥ 32 dB (acceptance threshold) |
| 3 | ≥ 26 dB |
| 2 | ≥ 20 dB |
| 1 | below 20 dB (or different dimensions) |

Text is vector content and is not touched by a profile, so an unchanged
text page scores 5. The rubric and the generated text/image fixtures that
exercise it are documented in `crates/mpdfu-editing/tests/compression.rs`.

## Preview and reported size

The GUI preview is computed from the **actual proposed output**: the engine
clones the document, applies the selected profile, renders page 1 of the
result, and reports the exact byte count of the bytes it would write. It is
recomputed when the input or profile options change and can be refreshed
explicitly. Nothing is written for a preview.

The CLI reports `source_bytes`, `output_bytes`, `delta_bytes` and `ratio` in
its JSON result. `output_bytes` is measured from the same in-memory byte
buffer that is written atomically, so it matches the file on disk exactly
(well within the required ±2%).

## CLI

```
mpdfu compress <INPUT> [--profile screen|ebook|printer|custom]
       [--dpi <24..1200>] [--quality <10..100>] [--out <PATH>]
```

```sh
mpdfu compress report.pdf --profile ebook
mpdfu compress report.pdf --profile custom --dpi 200 --quality 70
mpdfu --json compress report.pdf --profile printer
```

- The default output is `<stem>-compress.pdf`, beside the input or in
  `--out-dir`. Inputs are never modified; an explicit `--out` that names the
  input is refused.
- An existing output is refused with exit `6` unless `--overwrite` is given.
  `--dry-run` reports the planned output and writes nothing. `--yes` does not
  enable overwriting.
- `--profile custom` without both `--dpi` and `--quality` is a usage error
  (exit `2`), as are out-of-range values and using those flags with another
  profile. A missing input is exit `3`, a wrong password exit `4`, a corrupt
  document exit `5`, cancellation exit `8`, and an internal failure exit `9`.
- Protected inputs use the global password sources (`--password`,
  `MPDFU_PASSWORD`, `--password-stdin`); passwords are never written to the
  result or logs.
- With `--json`, the envelope's `result` follows
  [`schemas/compress-result.json`](../crates/mpdfu-cli/schemas/compress-result.json).

## GUI workflow

1. Enter the input path and, if needed, its password.
2. Pick a profile. For **Custom**, set the DPI and quality controls.
3. Check the projected before/after sizes, change, ratio and page preview.
4. Set an optional output path/folder, overwrite and dry-run flags.
5. Press **Compress**. The work runs on the shared background job manager
   with progress and cooperative **Cancel**; a cancelled run writes nothing.
6. The result panel shows the summary, output path and warnings.

All controls are reachable by keyboard and carry accessible names; every
visible string comes from the string bundle.

## Limits

- Image re-encoding is lossy for `screen`, `ebook` and `custom`; `printer`
  is the lossless choice.
- Only supported 8-bit colour spaces and decodable codecs are re-encoded;
  unsupported codecs, CMYK/four-component spaces and non-RGB interpretations
  are reported and skipped with their original bytes intact.
- The DPI cap is an estimate based on the page box, not a measurement of the
  image's actual placement transform. An image drawn small will keep more
  resolution than an image drawn full-page.
- Soft-masked images are skipped rather than re-encoded, so their transparency
  is preserved; the operation summary says so.
- Filter-less raw image streams are supported, but streams with unusual
  `/Decode` inversions or non-8-bit components are skipped with a warning.
- Very large pages are bounded by the engine's render caps during preview.
- Everything is local and offline: no uploads, no telemetry, no account.
