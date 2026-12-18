# Conversion fidelity harness

This directory contains the generated acceptance corpus and the repeatable
conversion harness. It uses only the Python standard library and the built
`mpdfu` binary; no document, font, licence or network resource is downloaded.

## Files

- `corpus.py` — builds 35 deterministic PDFs (single/multi-column text,
  lists, simple tables, embedded images, scanned inputs and WinAnsi text)
  plus a manifest with the expected words and structure.
- `fidelity.py` — runs `mpdfu convert` for every target, reopens outputs,
  measures thresholds and writes evidence.

## Usage

```sh
python tools/verify/convert/corpus.py build --out <DIR>/corpus
python tools/verify/convert/fidelity.py --out <DIR> \
  --mpdfu target/debug/mpdfu [--quick] [--ocr] [--self-test] [--report-json PATH]
```

`--quick` samples one document per category and is used by
`tools/verify/verify_all.py --fast`. `--ocr` exercises scanned inputs through
the local helper when `MPDFU_TESSERACT` and `TESSDATA_PREFIX` are configured;
otherwise OCR is reported as PENDING with the exact blocker. A missing
independent PDF/A checker is likewise PENDING, never a fake pass. No FAIL is
suppressed. `--self-test` proves that a real converter JSON with
`ruleStatus: FAILED`/`failedRules` is scored FAIL, that a deliberately
nonconforming PDF is detected by the checker, and that blank/tiny images fail
the rubric. Put the checker on `PATH` as `verapdf` to exercise the detection
test; no checker is bundled or required by the product.

## Measured thresholds

| Metric | Gate |
| --- | --- |
| Page order | 100% of documents |
| Word recall | >= 99% per document |
| Image rubric (source-resolution + edge fidelity) | >= 4/5 |
| Simple-table structure | >= 90% of table documents |
| List items | preserved as list paragraphs with a real style |
| WinAnsi phrases | exact in all six text targets |
| Scanned OCR recall (TXT and DOCX) | >= 0.95 |
| HTML external URLs | 0 |
| PDF/A independent checker | zero failed rules for 1b/2b/3b when installed |
| Batch | 20 items across three different page ranges |

Evidence is written to `<DIR>/convert-results.json` (per document and all
checks), `<DIR>/convert-fidelity.csv`, the machine report passed to
`--report-json`, and `verapdf-<profile>.json` raw checker reports.

## Honest limitations

The structural checks verify the header/version, trailer `/ID`, absence of an
xref stream in A-1b, output intent, XMP `pdfaid` profile/conformance and
metadata. They do not alone prove conformance. PDF/A outputs are rasterized
and lose the original vector/tag structure and reliable searchability.
Conformance is only reported when an independent checker is installed locally
and returns `compliant: true` with zero failed rules; otherwise the harness
prints an explicit PENDING blocker. A regex over raw text can never substitute
for parsing the checker's JSON (the old `"violation"` regex produced a
false-green on a failing report).
