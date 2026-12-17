# Word-recall harness

`word_recall.py` is the committed quality gate for the clean English OCR
corpus. It generates 50 deterministic pages of machine-printed English at
300 dpi from system fonts, records word-level ground truth, recognises each
page with the local helper, and reports word recall (correct reference words
over all reference words).

```sh
python tools/verify/ocr/word_recall.py --out <DIR>
python tools/verify/ocr/word_recall.py --out <DIR> --self-test
```

- Release gate: `word_recall >= 0.95` on the clean English corpus only.
- Output: `word-recall.json` (machine-readable verdict) and `ocr-truth.json`
  (generated ground truth). A non-zero exit means the gate failed.
- `--self-test` deliberately degrades the corpus (small type, reduced
  effective resolution, speckle noise) and requires a below-threshold score,
  proving the gate is not tautological.
- The corpus contains no third-party documents: every word comes from a
  fixed local vocabulary and a fixed seed.

Requires Python 3, Pillow, and a local Tesseract helper (`MPDFU_TESSERACT`
or `PATH`) with English data (`TESSDATA_PREFIX` or a standard system path).
No network access is used.
