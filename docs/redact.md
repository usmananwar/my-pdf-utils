# True redaction

Redaction in `my-pdf-utils` **removes** content; it does not merely draw a
black box over it. The implementation lives in `mpdfu-engine` (the only
component that writes PDF bytes) and `mpdfu-editing` (the job both frontends
share). The CLI verb is `redact`; the desktop app has a **Redact** workspace
on the **Edit & Redact** screen. Everything runs offline, on your computer.

> **Destructive.** Redaction cannot be undone. Work on a copy, check the
> preview, and keep the original if you still need it.

## Coordinate semantics

Rectangles use **PDF page coordinates**: 1-based page numbers, a bottom-left
origin, and values in points (`72 pt = 1 inch`). A rectangle is
`X,Y,W,H`, where `X,Y` is the lower-left corner and `W,H` are positive
extents. The CLI accepts a repeated `--rect PAGE,X,Y,W,H`, or a four-value
`--rect X,Y,W,H` after `--page N`. Rectangles must be non-empty and lie
inside the page (a small 0.5 pt tolerance is allowed for rounding); invalid
rectangles are a usage error (exit `2`) before anything is written.

## How removal works

For each targeted page the engine:

1. Renders the page at high resolution (default **240 dpi**, configurable).
2. Paints the requested rectangles with opaque black pixels.
3. Replaces the page's entire content stream with one full-page image XObject
   containing that rendered bitmap.
4. Removes the page's annotations, metadata, optional-content properties and
   structure references.

The old content stream, its fonts and its image XObjects then become
unreachable. The engine compresses the remaining streams, replaces the
information dictionary with a minimal one, and removes all objects not
reachable from the trailer. Because the output is written as a fresh file,
**no earlier incremental revision survives**.

Document-level hidden data is scrubbed **globally**: XMP metadata, custom
information keys, embedded-file attachments, the outline tree, the
interactive form, optional-content groups, structure trees and every
annotation are removed from the whole document. This is intentional: it is
what makes a "zero sentinel in any structure" guarantee possible. A
sentinel that existed only in a hidden layer or an attachment cannot remain
in the output.

### What remains, and what is lost

- **Unredacted pages** keep their original content streams and remain valid
  and searchable; their ordinary body text is untouched by the global scrub.
- **Redacted pages** become a high-resolution image. The black regions are
  opaque and no redaction marks or annotation objects remain. Text *outside*
  the rectangles on a redacted page is still visible, but it has been
  rasterised and is **no longer searchable, selectable, or accessible**. This
  is a documented trade-off of the removal method; if searchability of that
  page matters, redact a reduced copy and keep a separate, access-controlled
  original.
- Column/text geometry is preserved visually (the page box and size do not
  change), but the semantic structure of a redacted page is not.

## Verification: the deep-scan harness

A committed harness builds a sentinel fixture and scans the redacted output:

```sh
python tools/verify/redaction/redaction_scan.py --out <TMP_DIR> [--cli PATH] \
    [--sentinel TOKEN] [--build]
```

The fixture plants unique tokens in body text inside the target rectangle,
hidden text/OCG layers, an image stream, annotation contents, an attachment,
the information dictionary, XMP metadata, and an appended incremental
revision. The harness checks that the fixture actually contains the tokens
(so the scan is not vacuous), then requires **zero** occurrences in raw
bytes, object/stream bodies (including Flate-decompressed streams) and
extracted literal text, while the untouched page keeps its own text and the
output reopens as the same number of pages. See
[tools/verify/redaction/README.md](../tools/verify/redaction/README.md).

The Rust tests in `crates/mpdfu-editing/tests/redaction.rs` add rasterised
pixel assertions (opaque black boxes), the whiteout hook check, bounds
validation, cancellation and output-safety checks, and a second
parser-based deep scan over a different fixture.

## CLI

```
mpdfu redact <INPUT> (--rect PAGE,X,Y,W,H | --page <N> --rect X,Y,W,H)...
       [--dpi <24..600>] [--yes] [--out <PATH>]
```

```sh
mpdfu redact contract.pdf --rect 1,72,600,300,120 --yes
mpdfu redact contract.pdf --page 2 --rect 40,700,200,40 --rect 40,600,200,40 \
       --yes --dry-run
mpdfu redact protected.pdf --password open --rect 1,0,0,200,200 --yes --overwrite
mpdfu --json redact contract.pdf --rect 1,0,0,200,200 --yes
```

- `redact` **requires `--yes`** to write; `--dry-run` needs no confirmation.
  `--yes` never enables overwriting. The CLI prints a plain-language
  consequence message when confirmation is missing.
- Output is `<stem>-redact.pdf` by default (relocated with `--out-dir`).
  An existing output is refused with exit `6` unless `--overwrite`; an
  explicit `--out` naming the input is refused even with `--overwrite --yes`.
- Inputs are never modified. Writes are atomic: a failure or cancellation
  leaves no partial output and no temporary file. Exit codes follow the
  [CLI contract](../crates/mpdfu-cli/README.md): `0` success, `2` usage,
  `3` missing input, `4` password, `5` corrupt input, `6` collision, `8`
  cancelled, `9` internal error.
- Protected inputs use the global password sources. The redacted copy is
  written unencrypted and the result warns about it.
- With `--json`, the envelope's `result` follows
  [`schemas/redact-result.json`](../crates/mpdfu-cli/schemas/redact-result.json).
  It reports what was removed and the exact byte sizes; it never echoes the
  removed content.

## GUI workflow

1. Open **Edit & Redact** and switch to **Redact**.
2. Enter the input path and optional password; choose the target page and
   rasterisation DPI.
3. Add rectangles by typing `X,Y,W,H` and pressing **Add rectangle**; remove
   a selected one with **Remove selected rectangle**. The page preview draws
   each queued rectangle as an opaque black box, so you can check placement
   before committing.
4. Read the consequence text, then tick the explicit confirmation checkbox.
   The run button stays disabled until you confirm (a dry run needs no
   confirmation).
5. Press **Redact permanently**. The work runs on the shared background job
   manager with progress and cooperative **Cancel**; the result panel shows
   the summary, output path and warnings.

All controls are keyboard reachable with accessible names and every visible
string comes from the string bundle.

## Permanent whiteout hook

Annotation tools can turn a removable whiteout into permanent removal by
calling the exported engine function
`mpdfu_engine::apply_permanent_whiteout(document, page, page_box)`. It takes
the same page-space rectangle as the redaction job and runs the identical
pipeline. An *unapplied* whiteout remains an ordinary, removable annotation;
only the explicit permanent action goes through this function. The hook is
covered by a test in `crates/mpdfu-editing/tests/redaction.rs`.

## Limits and non-goals

- Redaction is destructive and global hidden-data scrubbing removes
  annotations, attachments, metadata, outlines, forms and optional-content
  layers from the entire document.
- Text on a redacted page is no longer searchable, selectable or exposed to
  assistive technology; only unredacted pages retain searchable text.
- The method relies on high-resolution rasterisation of the affected page;
  very small or thin content outside a rectangle may be visually degraded.
- PDF page rotations are not compensated in the placement maths; redact
  unrotated pages for exact box placement.
- Redaction does not rewrite digital signatures; a signed document's
  signature will no longer validate after redaction.
- This is local software: no network, no upload, no telemetry, and no
  reliance on any external PDF service.
