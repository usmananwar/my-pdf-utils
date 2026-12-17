# Offline OCR

OCR turns a scan or an image-only PDF into a **searchable PDF**: the original
page image is kept exactly as it was, and an invisible text layer is added on
top so words can be searched, selected, copied, and passed to conversion or
editing flows. Everything happens on this computer. There is no upload, no
account, no telemetry, and no network call at runtime.

## Helper and language data

The engine is [Tesseract](https://github.com/tesseract-ocr/tesseract), an
Apache-2.0 open-source OCR program. It is used as a **separate local helper
executable**, never linked into the product, and is invoked with an explicit
argument vector (no shell interpolation of user content):

```
tesseract <local-image.png> stdout -l <codes> --psm 6 tsv
```

Language models are Tesseract `.traineddata` files read from a local
`tessdata` directory. English (`eng`) works offline as long as that data is
present; the shipped bundle and installer notes are in
[`tools/ocr/README.md`](../tools/ocr/README.md). The helper is discovered in
this order:

1. `--helper <PATH>` (CLI) or the helper-path field (GUI);
2. `MPDFU_TESSERACT` environment variable;
3. `tesseract` / `tesseract.exe` on `PATH`.

The tessdata directory comes from `--tessdata`, `TESSDATA_PREFIX`, a
`tessdata` directory next to the helper, or a standard system location. At
first use the product checks that the helper is executable (and, when
`--helper-sha256` is supplied, that its SHA-256 matches) and that
`eng.traineddata` has a valid header. A missing, unstartable, or tampered
helper reports a clear diagnostic and writes nothing; it never falls back to
fake recognition.

## CLI usage

```
mpdfu ocr scan.pdf
mpdfu ocr scan.pdf --pages 1-3,5,last --lang eng --orientation auto --json
mpdfu ocr photo.png --helper /local/bin/tesseract --tessdata /local/tessdata
mpdfu langpack list
mpdfu langpack install --dir ./language-packs --lang fra
mpdfu langpack remove fra
```

- `--pages` uses the shared 1-based range syntax (`all`, `1-3,5,last`,
  `4-`). Only selected pages gain a text layer; unselected pages keep their
  original content bytes.
- `--lang` is repeatable or comma-separated. English works out of the box;
  every other language must first be installed as a local pack.
- `--dpi` (72–600, default 300) controls rasterisation for PDF pages.
- `--orientation` / `--deskew` accept `auto` (correct only when a meaningful
  skew is measured), `on` (always run the correction pass), and `off` (leave
  page geometry untouched).
- `--helper`, `--helper-sha256`, `--tessdata`, and `--config-dir` make
  portable installs and hermetic tests possible without touching global
  state.
- Output is `<stem>-ocr.pdf` (relocated by `--out-dir`, renamed by `--out`),
  written atomically. `--dry-run` plans the output without starting the
  helper; an existing target needs `--overwrite` (exit 6). Encrypted inputs
  use the global password sources and the output is unencrypted, with a
  warning.

Exit codes are the shared CLI codes: `0` success, `2` usage/missing helper,
`3` missing input, `4` password, `5` unsupported input, `6` collision,
`8` cancellation, `9` internal error. Batch runs that finish with failed
items use `7`.

## Language packs

A pack is a `.traineddata` file. `langpack install --dir <DIR>` copies valid
files from a **local directory** into `<config-dir>/tessdata` (the per-user
config directory from `AppDirs`); nothing is fetched. Each file is checked
for a safe name, a minimum size, and the traineddata header before an atomic
copy. `langpack list` reports codes, sizes and SHA-256 checksums;
`langpack remove <CODE>` deletes them. Invalid packs fail with a clear usage
error and no partial install.

## Searchable text layer

The text layer uses PDF text rendering mode `3` (neither fill nor stroke),
so it is searchable and copyable but visually imperceptible. Each word gets
its own text matrix at the measured baseline and a horizontal scale derived
from the recognised word box. The standard Helvetica font with `WinAnsi`
encoding is used, so no font program is embedded. Sampled baselines are
checked to be within **5 pt** of the expected position. Untouched pages keep
their original image XObject and content bytes.

## Orientation and deskew

`off` performs no geometric preprocessing. `auto` and `on` estimate the
correction angle from the page image's row-ink profile (the angle whose
rotated projection has the sharpest text rows) and rotate the raster before
the final recognition pass. Generated fixtures skewed by ±3° show the
measured angle reduced from about 3° to below 0.5° in `auto`/`on`, while
`off` leaves the geometry unchanged. Large rotations, curved pages, and
skew beyond a few degrees are outside this method's range.

## Batch OCR

For many files, use the generic batch runner:

```
mpdfu batch --operation ocr --input-list scans.txt \
       --arg --orientation --arg auto --arg '{input}' \
       --report ocr-report.json --json
```

(Use the runner's documented `--input-list`, `--arg`, and cancellation
flags.) Each file reports its own status; failures do not stop the queue
unless the runner is told to, cancelled or failed items commit nothing, and
inputs are never modified.

## Quality gate

`tools/verify/ocr/word_recall.py` builds a deterministic **50-page** corpus
of clean machine-printed English at **300 dpi** from system fonts, with word
ground truth, and measures word recall:

```
python tools/verify/ocr/word_recall.py --out <DIR>
python tools/verify/ocr/word_recall.py --out <DIR> --self-test
```

The release gate is **>= 95%** on the clean English corpus. The latest local
run measured **100%** (7,200 / 7,200 words) with Tesseract 5.4.0. The
`--self-test` builds a deliberately degraded corpus and must fail below the
threshold (it measured 0.4%), proving the gate can fail. Only English has a
numeric threshold; other languages are best-effort.

## Limitations

- Non-English languages are best effort; no accuracy gate is claimed.
- Handwriting, mathematics, complex scripts, and dense tables are not
  guaranteed.
- Text-layer alignment is approximate (checked at 5 pt for sampled lines);
  non-Latin encodings and rotated pages may shift or drop words.
- `--pdf`-style output with a modified original stream is never produced:
  the image content is preserved and only a text layer is appended.
- All processing is local; language packs install only from a local folder.
