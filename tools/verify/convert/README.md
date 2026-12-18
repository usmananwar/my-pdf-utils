# Conversion fidelity harness

This directory contains the generated acceptance corpus and the repeatable
conversion harness. It uses only the Python standard library and the built
`mpdfu` binary; no document, font, licence or network resource is downloaded.

## Files

- `corpus.py` — builds 32 deterministic PDFs (single/multi-column text,
  lists, simple tables, embedded images and scanned inputs) plus a manifest
  with the expected words and structure.
- `fidelity.py` — runs `mpdfu convert` for every target, reopens outputs,
  measures thresholds and writes evidence.

## Usage

```sh
python tools/verify/convert/corpus.py build --out <DIR>/corpus
python tools/verify/convert/fidelity.py --out <DIR> \
  --mpdfu target/debug/mpdfu [--quick] [--ocr] [--report-json PATH]
```

`--quick` samples one document per category and is used by
`tools/verify/verify_all.py --fast`. `--ocr` exercises scanned inputs through
the local helper when `MPDFU_TESSERACT` and `TESSDATA_PREFIX` are configured;
otherwise OCR is reported as PENDING with the exact blocker. A missing
independent PDF/A checker is likewise PENDING, never a fake pass. No FAIL is
suppressed.

## Measured thresholds

| Metric | Gate |
| --- | --- |
| Page order | 100% of documents |
| Word recall | >= 99% per document |
| Image legibility rubric | >= 4/5 |
| Simple-table structure | >= 90% of table documents |
| List items | preserved as list paragraphs |
| HTML external URLs | 0 |

Evidence is written to `<DIR>/convert-results.json` (per document, all
measured values) and `<DIR>/convert-fidelity.csv`.

## Honest limitations

The PDF/A checks verify the PDF header, page order, output intent, XMP
`pdfaid` profile/conformance, and metadata presence. They **do not** prove
conformance: PDF/A outputs are rasterized with a minimal generated colour
profile and lose the original vector/tag structure. Conformance is only
reported when an independent checker is installed locally and runs cleanly;
otherwise the harness prints an explicit PENDING blocker.
