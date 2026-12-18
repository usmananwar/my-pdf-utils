# Convert documents offline

The `convert` verb and the **Convert** tab of the desktop application turn a
local PDF into editable documents, text, page images, or a PDF/A-style
archival PDF. Everything runs on this computer. There are no network calls,
no downloads and no cloud services.

## Targets

| Target | Output | Notes |
| --- | --- | --- |
| `docx` | WordprocessingML package | One paragraph per extracted text line; list lines become `ListParagraph` paragraphs. Layout is not reproduced. |
| `xlsx` | SpreadsheetML workbook | Text lines are grouped into rows by vertical position and into cells by horizontal gaps; simple tables become structured cells. |
| `pptx` | PresentationML package | One slide per selected page; each slide contains the extracted text lines. |
| `html` | Self-contained HTML 5 | Text and formatting are inline; scanned pages fall back to embedded data-URI images. No external URLs. |
| `rtf` | Rich Text Format | Plain paragraphs with page breaks; Unicode characters use RTF escapes. |
| `txt` | UTF-8 plain text | One line per extracted line, with a form-feed separator between pages. |
| `png`, `jpg`, `tiff` | One image per page | Selected page order; multi-page output is named `<stem>-page-NNN.<ext>`. |
| `pdfa` | Archival-style PDF | Rasterized pages plus an sRGB output intent and PDF/A identifier metadata. See the limitation note below. |

## CLI

```sh
mpdfu convert <FORMAT> <INPUT> [--out PATH] [--pages RANGES] \
  [--pdfa-profile 2b|1b|3b] [--dpi N] [--jpeg-quality N] \
  [--ocr] [--ocr-lang CODE] [--ocr-helper PATH] \
  [--ocr-tessdata DIR] [--ocr-dpi N] [GLOBAL FLAGS]
```

Examples:

```sh
mpdfu convert docx report.pdf --pages 1-3,5 --out report.docx
mpdfu convert png report.pdf --dpi 150 --out-dir ./pages --json
mpdfu convert pdfa report.pdf --pdfa-profile 2b --out archive.pdf
mpdfu convert txt scan.pdf --ocr --ocr-lang eng --json
mpdfu batch --operation convert --input-list files.txt \
  --arg txt --arg --pages --arg 1 --arg '{input}' --out-dir ./converted
```

Page ranges are 1-based and accept `N`, `A-B`, `A-`, `last` and `last-N`,
separated by commas. Outputs are planned with the runtime naming rules,
written atomically, and never overwrite an existing file unless `--overwrite`
is supplied. An explicit output equal to the input is refused as a usage error
(exit `2`) before any collision check, so the input is never modified.
`--dry-run` prints the planned output without writing anything. JSON mode
emits exactly one envelope on stdout; the envelope carries warnings in its
`warnings` field, and **nothing is written to stderr** in JSON mode (human
mode prints progress and warnings to stderr). `--out-dir` without a writable
directory still maps to the shared write error (exit `9`); that is existing
runtime behaviour, not a conversion-specific diagnostic.

### Scanned and image-only PDFs

Text targets normally use the engine's text extraction. When a selected page
has no extractable text, pass `--ocr` to route the input through the local OCR
verb (`mpdfu ocr`) before conversion. Supply an explicit local helper and
tessdata with `--ocr-helper` and `--ocr-tessdata`, or configure the local OCR
environment described in [docs/ocr.md](ocr.md). Without a helper the command
fails with a clear diagnostic; it never contacts a network service. The
fidelity harness gates scanned output at **>= 0.95** word recall for both TXT
and DOCX (the local English helper measures 1.000 on the committed fixture).
OCR flags are emitted only when OCR is enabled, so the GUI form and the CLI
build equivalent tasks with OCR both off and on.

## GUI

Open the **Convert** tab in the conversion workspace. Choose a source PDF,
target format, page range and output path, then select **Convert PDF**. The
job manager shows progress and supports cancellation; results and warnings
appear in the result area. The form exposes the same options as the CLI, and
the equivalence test compares the task built from the form with the task
parsed from equivalent CLI arguments. The in-app help repeats the limitation
note below.

## Fidelity and acceptance evidence

A generated corpus of 35 local PDFs covers single-column text, multi-column
text, lists, simple tables, embedded images, scanned pages and WinAnsi text
(`Café`, en/em dashes, curly quotes, `€`). The repeatable harness in
[tools/verify/convert/README.md](../tools/verify/convert/README.md) reopens
every output and measures:

- 100% page order preservation (page markers in source order),
- at least 99% word-level recall per document,
- exact preservation of WinAnsi phrases in TXT/HTML/RTF/DOCX/XLSX/PPTX,
- image rubric at least 4/5, derived from the source MediaBox at the requested
  DPI and edge detail (blank, flat and half-resolution pages fail),
- at least 90% of simple tables recognized as structured cells,
- list items preserved as list paragraphs backed by a real `styles.xml`,
- zero external URLs in HTML,
- deterministic naming, collision/overwrite/dry-run safety, page ranges, an
  output-equals-input usage guard (exit `2`), and a 20-file batch split into
  three queues with different page ranges.

Run it with:

```sh
python tools/verify/convert/fidelity.py --out <DIR> --mpdfu target/debug/mpdfu --ocr
```

It writes `convert-results.json` (per-document results) and
`convert-fidelity.csv` (the fidelity table). `verify_all.py --fast` runs a
sampled pass so CI stays fast; the full corpus pass is the acceptance run.

## Limits (important)

Conversion is **best-effort extraction and re-creation**, not a visual copy:

- Complex multi-column layout, reading order, charts, equations, shapes,
  form fields, annotations and precise font styling are not preserved.
- Embedded images are rendered for image/PDF-A targets but are not generally
  reinserted into Word, spreadsheet, presentation, RTF or text documents.
- Text extraction reads simple fonts as WinAnsi (CP1252): accented Latin-1
  letters, en/em dashes, curly quotes and `€` are preserved in every text
  target. Fonts using other encodings without a `ToUnicode` map can still
  produce replacement characters; complex scripts and non-Latin text may lose
  fidelity.
- OCR quality depends entirely on the locally installed helper and language
  data; scanned output is never claimed to be exact.
- **PDF/A conformance is checker-verified for the committed corpus, not
  certified by this implementation.** Outputs rasterize pages and embed an
  sRGB output intent plus XMP `pdfaid` metadata for the selected profile, but
  they do not preserve the original vector or tag structure. The invisible
  text overlay uses a non-embedded standard font; the independent checker
  accepts it for these profiles, but it is not a substitute for tagged,
  searchable archival output. An independent conformance checker is run by the
  harness when available; archived evidence records the checker version and
  zero failed rules for PDF/A-1b/2b/3b. Without a checker result the harness
  reports PENDING and no conformance is claimed.

These notes are shown in the in-app help as well.
