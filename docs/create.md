# Create: images and scanners to PDF

Create builds PDFs from local raster images and from a connected scanner. It
runs entirely on this computer: decoded pixels, layout, scanning helpers and
optional OCR never leave the machine, and no network access is used.

## Image to PDF

`mpdfu image2pdf <INPUT>...` accepts PNG, JPEG, TIFF (including multi-page
TIFF), BMP and WebP. Each input frame becomes one page in a single PDF.

- **Ordering** — by default images are sorted by file name (case-insensitive,
  byte order on ties), so the same set always produces the same document. Use
  `--order input` (or reorder the list in the GUI) to keep the supplied order.
- **Page and layout** — `--page-size a4|letter|<W>x<H>[mm|in|pt]` (default A4),
  `--orientation portrait|landscape` (default portrait), `--margin <points>`
  (default 36). `--fit fit|actual|crop` selects fit-to-page (the default),
  native size at `--actual-dpi` (default 300), or crop-to-content (visible
  bounds) followed by fit. Images are centred on the sheet; native-size pages
  that exceed the sheet are clipped and reported as a warning.
- **EXIF orientation** — JPEG, TIFF and WebP orientation tags are applied before
  layout, so a sideways photo produces an upright page.
- **Safety and naming** — output is `<first-stem>-image2pdf.pdf`, relocated by
  `--out-dir`, renamed by `--out` or `--base-stem`, and written atomically. An
  existing target requires `--overwrite` (exit 6); `--dry-run` plans the name
  without writing or starting any helper. Input files are never modified.
- **Determinism** — the builder emits fixed metadata and no random PDF
  identifiers; `--deterministic` adds a fixed timestamp. Identical inputs and
  options produce byte-identical PDFs. Every result is reopened through the
  engine before it is written, so corrupt input never leaves a partial PDF.

Exit codes follow the shared CLI table: `0` success, `2` usage, `3` missing
input, `5` unsupported/corrupt image, `6` collision, `8` cancellation, `9`
internal error.

## OCR-assisted creation

`--ocr` runs the real local OCR stage in the same run and returns a searchable
PDF. The image-only PDF is staged in a private temporary directory; the
conversion domain shells out to the **current `mpdfu` executable** with an
explicit argument vector (`ocr <temp.pdf> --lang ... --out <temp-ocr.pdf>`), so
no domain-to-domain dependency is introduced. The OCR verb owns helper
discovery and the invisible text layer (rendering mode 3). The verified result
replaces the image-only bytes; the original page image is preserved.

Flags: `--ocr-lang <CODE>` (default `eng`), `--ocr-helper <PATH>`,
`--ocr-tessdata <DIR>`, `--ocr-dpi <N>` (72-600, default 300). Helper discovery
otherwise follows `docs/ocr.md`. With OCR disabled no text layer is added and
no helper is started. If the helper is missing or fails, the run reports a
clear usage error and writes nothing; it never fakes recognition.

```
mpdfu image2pdf front.png back.jpg --page-size a4 --fit fit
mpdfu image2pdf scan.tiff --orientation landscape --order input --json
mpdfu image2pdf page.png --ocr --ocr-lang eng --ocr-helper /local/bin/helper
```

## Scanner capture

`mpdfu scan` uses one local adapter, selected by `--backend`:

| Backend | Platform | Local mechanism |
| --- | --- | --- |
| `sane` | Linux | `scanimage` CLI (device list, options, PNG capture) |
| `wia` | Windows | bundled PowerShell/C# helper using WIA COM |
| `imagecapture` | macOS | bundled Swift helper using ImageCaptureCore |

All helpers are invoked with explicit argv (never a shell), with a hard
`--timeout` (default 30 s, 1-600) that kills a stuck process. Capture settings
`--dpi` (50-1200, default 300), `--color` (`color`/`grayscale`/`monochrome`,
default 24-bit color), `--duplex` (`single`/`long-edge`/`short-edge`, default
single), `--page-size` (default A4), `--multi-page`/`--single-page`, `--max-pages`
(default 20) and `--device` are validated against reported device capabilities
before acquisition. `--list-devices` and `--list-backends` inspect what is
locally available; `--save-settings` persists overrides in the per-user config
directory (see `PresetStore`), and the GUI loads the same values.

The captured PNG pages go through the same layout, verification and optional
OCR path as `image2pdf`, producing `<base-stem>-scan.pdf` (default `scan-scan.pdf`).
The mock backend used by contract tests is intentionally rejected from the
user-facing CLI.

When no helper or device exists the command exits with an actionable
unsupported diagnostic (no crash, no hang, no fake PDF). A platform without a
tested native adapter is reported honestly as unavailable rather than
simulated. Hardware validation is a **manual release gate**, documented in
[`tools/create/README.md`](../tools/create/README.md); CI proves only the
adapter contract with mocks and the error paths with real helper discovery.

## GUI

The Create screen (Convert domain) has two keyboard-reachable panels:

- **Image to PDF** — type a local image path into the entry field and choose
  **Add file**, then remove/reorder entries; page size, orientation, margin,
  placement, ordering, OCR toggle/language/helper/tessdata, output path and
  directory, overwrite and dry run. **Refresh preview** shows a real scaled
  thumbnail of the first image plus a page-count summary (multi-page TIFF
  frames are counted from container metadata, not assumed) and the chosen
  size/orientation/placement.
- **Scanner** — backend/device selection, settings (including page size),
  multi-page collection, device refresh, output name/directory, **Save
  settings**, and after a run a real thumbnail of the first captured page
  (retained as a small PNG before the capture workspace is removed) plus a
  text summary of page count and placed-page geometry. For large or many-page
  scans only the first page is previewed, deliberately.

Both panels run on the shared `JobManager`: progress is streamed per image,
page and capture stage, and the cancel flag is passed into the controllers so
a worker stops between stages and kills a running helper promptly. The image
panel calls the same task builder and PDF writer as the CLI, with an OCR
assistant that calls the OCR domain directly inside the GUI process (it never
starts the GUI binary as if it were `mpdfu`). The equivalence test asserts that
the form and the flags build identical tasks and byte-identical PDFs; the
OCR-enabled path is covered by the real-helper CLI test and the GUI assistant
probe. Every visible string comes from `en.json` through `TextId`.

## Limitations

- Multi-page TIFF is supported for 8-bit grayscale/RGB/RGBA/GrayA; other TIFF
  colour types and bit depths fail with a clear diagnostic.
- Cropping detects near-white content by a fixed threshold; complex backgrounds
  may crop less than expected.
- OCR accuracy, language coverage and alignment limits are those in
  `docs/ocr.md`. Searchable text is best effort on non-English pages.
- Scanning depends on a real local helper and device. No download, network, or
  virtual scanner is ever used, and no hardware result is claimed by CI.
- Page size: WIA sets the selected item’s `WIA_IPS_PAGE_SIZE` where the driver
  supports A4/Letter;
  Image Capture sets the feeder document type where the unit reports it. SANE
  has no portable page-size option, so there the requested size is applied to
  PDF page geometry only. Every adapter emits `SETTING|...` notices for
  unsupported settings; these are surfaced as warnings in human and JSON
  CLI output and in the GUI result, not silently discarded.
- Helper scripts are parse-checked (Windows) and type-checked (macOS) in CI;
  functional scanning needs hardware and is a manual release gate (see
  `tools/create/README.md`).
