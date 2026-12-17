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

The tessdata directory comes from `--tessdata`, `TESSDATA_PREFIX`, the
installed language-pack store (`<config-dir>/tessdata`), a `tessdata`
directory next to the helper, or a standard system location. When the
requested languages live in more than one of those places, the run stages a
merged copy of the data in a private temporary directory for the helper and
deletes that directory when the run ends; the staged copy is an ordinary
writable temporary directory created fresh for the run. At first use
the product checks that the helper is executable (and, when
`--helper-sha256` is supplied, that its SHA-256 matches) and that
`eng.traineddata` has a valid header. A missing, unstartable, or tampered
helper reports a clear diagnostic and writes nothing; it never falls back to
fake recognition.

Orientation detection additionally needs `osd.traineddata` in the effective
tessdata directory. Without it, rotated pages are not detected (see
[Limitations](#limitations)).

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
- `--lang` is repeatable or comma-separated. An explicit `--lang` **replaces**
  the default English list (the GUI language field behaves the same way), so
  `--lang fra` recognises French only; without `--lang` the run uses `eng`.
  English works out of the box; every other language must first be installed
  as a local pack. Requesting a language that is installed nowhere fails with
  an actionable usage error before any recognition — the helper never
  silently falls back to English.
- `--dpi` (72–600, default 300) controls rasterisation for PDF pages.
- `--orientation` / `--deskew` accept `auto` (correct only when a meaningful
  skew is measured), `on` (always run the correction pass), and `off` (leave
  page geometry untouched; a page detected as sideways is skipped instead of
  being filled with unreadable words).
- `--helper`, `--helper-sha256`, `--tessdata`, and `--config-dir` make
  portable installs and hermetic tests possible without touching global
  state. `--config-dir` selects the language-pack store the run reads.
- Output is `<stem>-ocr.pdf` — **always a PDF**, including for image inputs
  such as `photo.png` (relocated by `--out-dir`, renamed by `--out`), written
  atomically. `--dry-run` plans the output without starting the helper; an
  existing target needs `--overwrite` (exit 6). Encrypted inputs use the
  global password sources and the output is unencrypted, with a warning.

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

Installed packs are read automatically: a later `ocr --lang <CODE>` sees the
store (through `--config-dir` or the per-user default) and, when the data
spans directories, runs the helper against a merged copy staged in a private
temporary directory, which is deleted when the run ends. The GUI uses the
same per-user store (`MPDFU_CONFIG_DIR` overrides it) for its pack list,
install button, and language field.

## Searchable text layer

The text layer uses PDF text rendering mode `3` (neither fill nor stroke),
so it is searchable and copyable but visually imperceptible. Each word gets
its own text matrix at the measured baseline and a horizontal scale derived
from the recognised word box. The standard Helvetica font with `WinAnsi`
encoding is used, so no font program is embedded. Sampled baselines are
checked to be within **5 pt** of the expected position. Untouched pages keep
their original image XObject and content bytes.

Page geometry is honoured end to end: word boxes come from the raster the
renderer produces — the visible `CropBox` (or `MediaBox`) already clipped and
already rotated by the page dictionary's `/Rotate` — and are mapped back
through the crop origin and the clockwise `/Rotate` into user space. The
emitted text matrix is counter-rotated with the page, so on a `90`/`180`/
`270` degree page the invisible text still reads horizontally and lands on
the ink of the page as it is displayed.

## Orientation and deskew

`off` performs no geometric preprocessing: the image bytes stay exactly as
they were, and a page whose orientation data reports a quarter turn is
skipped (counted as skipped, no text layer) rather than filled with words
that cannot be read upright.

`auto` and `on` first correct the page orientation in quarter turns using
the helper's orientation detection (`osd.traineddata`; `Rotate:`/`Orientation
in degrees:` output). A detection is applied only when its reported
`Orientation confidence` clears the empirical cutoff of **1.5**: sparse text
can be guessed upside-down with a confidence near 1 (observed 0.94 and 1.09
on bogus input), while genuine detections on real pages score about 1.9 and
higher. Detections below the cutoff — and output without a confidence line
at all — are skipped, leaving the page uncorrected instead of rotating it on
a guess; the cutoff is a measured heuristic, not a guarantee, so a
low-confidence quarter turn stays uncorrected. The run then estimates the
remaining skew from the page image's row-ink profile (the angle whose
rotated projection has the sharpest text rows) and rotates the raster
before the final recognition pass. The recognised word boxes are mapped back
onto the untouched page image, so the invisible text layer still lines up
with the original ink.

Generated fixtures skewed by ±3° — built with an independent forward
rotation and measured with an independent projection probe — show the
measured angle reduced from about 3° to below 0.5° in `auto`/`on`, while
`off` reports the uncorrected angle and leaves the geometry unchanged.
Quarter-turned inputs (90°/270°) are detected and corrected in `auto`/`on`
and recognise the real words. Large rotations, curved pages, and skew beyond
a few degrees are outside this method's range.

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

The GUI's OCR panel runs the same controller: the input field processes a
single file, and the **batch input list** (one path per line, `#` comments
ignored) processes each listed file separately with the same options —
failures are reported per file without stopping the queue, and cancellation
stops between files (outputs already committed are kept, the file in flight
writes nothing). Use the runner above when you need a JSON report.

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

- Non-English languages are best effort; no accuracy gate is claimed. A
  requested language whose pack is not installed fails clearly instead of
  falling back to English.
- Handwriting, mathematics, complex scripts, and dense tables are not
  guaranteed.
- Text-layer alignment is approximate (checked at 5 pt against the rendered
  ink); non-Latin encodings may shift or drop words.
- Orientation correction needs the helper's orientation data
  (`osd.traineddata`) and handles quarter turns plus small skews (about
  ±3°); curved pages, larger rotations, and pages without detectable text
  lines are outside its range. A detected quarter turn whose orientation
  confidence is below the empirical 1.5 cutoff is skipped rather than
  applied, so sparse text may stay uncorrected. With `--orientation off`, a
  sideways page is skipped rather than misread.
- `--pdf`-style output with a modified original stream is never produced:
  the image content is preserved and only a text layer is appended.
- All processing is local; language packs install only from a local folder.
  The helper itself is not bundled in this repository — see
  [`tools/ocr/README.md`](../tools/ocr/README.md) for the pinned helper
  build, checksums, and license notes.
