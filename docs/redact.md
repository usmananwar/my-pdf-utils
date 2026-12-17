# True redaction

Redaction in `my-pdf-utils` **removes** content; it does not merely draw a
black box over it. The implementation lives in `mpdfu-engine` (the only
component that writes PDF bytes) and `mpdfu-editing` (the job both frontends
share). The CLI verb is `redact`; the desktop app has a **Redact** workspace
on the **Edit & Redact** screen. Everything runs offline, on your computer.

> **Destructive.** Redaction cannot be undone. Work on a copy, check the
> preview, and keep the original if you still need it.

## Coordinate semantics

Rectangles use **absolute PDF user-space coordinates**: 1-based page
numbers, the untransformed page's lower-left origin, and values in points
(`72 pt = 1 inch`). `X,Y,W,H` gives the lower-left corner and positive
extents. The CLI accepts a repeated `--rect PAGE,X,Y,W,H`, or a four-value
`--rect X,Y,W,H` after `--page N`.

Rectangles are validated against the page's **MediaBox** in that same user
space, with a small 0.5 pt tolerance. A non-zero CropBox origin therefore
does not shift or reject a legitimate rectangle. For rasterisation the
rectangle is intersected with the CropBox, translated by the CropBox origin
and mapped through `/Rotate` (0, 90, 180 or 270 degrees); the rendered page
is counter-rotated, painted black in the displayed area, then embedded at
the CropBox so the page keeps its original rotation, MediaBox and CropBox.
A rectangle outside the MediaBox is a usage error (exit `2`). Pages with a
rotation other than a multiple of 90 are rejected with a clear message.

## How removal works

For each targeted page the engine:

1. Renders the page at high resolution (default **240 dpi**, configurable).
2. Paints the requested rectangles with opaque black pixels in displayed
   coordinates, then counter-rotates the bitmap into page space.
3. Replaces the page's original content with that full-page raster
   background: the original text, images, hidden operators and annotations
   are gone.
4. Reconstructs an **invisible** text layer from visible text spans whose
   boxes lie wholly outside every redaction rectangle. Only ordinary visible
   text operators are considered: text with render mode 3/7 (invisible or
   clip-only), text inside `BDC`/`EMC` marked-content sequences, text outside
   the visible CropBox, and text overlapping any rectangle are discarded.
   The layer uses render mode 3 (`Tr`), so it is invisible but searchable,
   selectable and exposed to assistive technology.

The old content stream, its fonts and image XObjects then become
unreachable. The engine compresses the remaining streams, replaces the
information dictionary with a minimal one, and removes all objects not
reachable from the trailer. Because the output is written as a fresh file,
**no earlier incremental revision survives**.

Document-level hidden data is scrubbed **across the whole document**: the
information dictionary (including custom keys), XMP, embedded-file
attachments, outline tree, interactive form, optional-content properties,
structure tree, `AF`/`Perms`/`PageLabels` entries and all annotations are
removed. Page-level `Annots`, `Metadata`, `PieceInfo`, `AA`, `Group` and
`StructParents` entries are removed from every page. This is what prevents a
sentinel that lived only in a hidden dictionary, attachment or previous
revision from surviving.

### What remains, and what is lost

- **Text outside the rectangles on a redacted page remains searchable,
  selectable and accessible** through the reconstructed invisible layer. The
  visible appearance is the untouched part of the raster background.
- The raster background is lossy relative to the original vector content:
  antialiasing and very thin marks outside a rectangle may be softened.
- Text reconstruction understands ordinary page-level text-showing
  operators. Text inside form XObjects, unusual encodings without a usable
  Unicode mapping, and text split across operators may not be recovered as
  meaningful text. Such spans are simply absent from the searchable layer;
  they are never guessed.
- `BDC`/`EMC` wrapped text is skipped even if it was visible, so tagged or
  optional-content text on a redacted page is not reconstructed.
- **Unredacted pages keep their original content streams and remain fully
  searchable.** The global scrub removes document-level hidden structures
  and annotations, but it does **not** rewrite invisible or optional-content
  *operator text* inside an unredacted page's content stream. A sentinel
  planted as ordinary hidden text on an unredacted page can therefore still
  be found there; place every sensitive string inside a redacted region or
  in a globally scrubbed structure.
- Page count, MediaBox, CropBox and `/Rotate` are preserved; the black boxes
  land at the intended displayed location for all four 90-degree rotations.

## Verification: the deep-scan harness

A committed harness builds a sentinel fixture and scans the redacted output:

```sh
python tools/verify/redaction/redaction_scan.py --out <TMP_DIR> [--cli PATH] \
    [--sentinel TOKEN] [--build]
```

The fixture plants tokens in body text inside the target rectangle, hidden
text/OCG layers, an image stream, annotation contents, an attachment, the
information dictionary, XMP metadata, and an appended incremental revision.
It also plants a distinct visible token **outside** the rectangle on the
same page. The harness requires **zero** targeted-token occurrences in raw
bytes, object/stream bodies (including Flate-decompressed streams) and
extracted literal text, while the outside token stays searchable, the
untouched page keeps its own text and the output reopens as two pages. See
[tools/verify/redaction/README.md](../tools/verify/redaction/README.md).

Rust tests in `crates/mpdfu-editing/tests/redaction.rs` add a second
parser-based deep scan, an independent text-operator/searchability probe,
black-pixel assertions for all four rotations and a non-zero CropBox origin,
bounds validation, the whiteout hook, cancellation, forced write faults and
output-safety checks.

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
  `--yes` never enables overwriting. Missing confirmation prints a
  plain-language consequence message.
- Output is `<stem>-redact.pdf` by default (relocated with `--out-dir`).
  An existing output is refused with exit `6` unless `--overwrite`; an
  explicit `--out` naming the input is refused even with `--overwrite --yes`.
- Inputs are never modified. Writes are atomic: forced I/O faults, failure
  or cancellation leave no partial output and no temporary file. Exit codes
  follow the [CLI contract](../crates/mpdfu-cli/README.md): `0` success,
  `2` usage, `3` missing input, `4` password, `5` corrupt input, `6`
  collision, `8` cancelled, `9` internal error.
- Protected inputs use the global password sources. The redacted copy is
  written unencrypted and the result warns about it.
- With `--json`, the envelope's `result` follows
  [`schemas/redact-result.json`](../crates/mpdfu-cli/schemas/redact-result.json).
  It reports what was removed and exact byte sizes; it never echoes the
  removed content.

## GUI workflow

1. Open **Edit & Redact** and switch to **Redact**.
2. Enter the input path and optional password; choose the target page and
   rasterisation DPI.
3. Add rectangles by typing `X,Y,W,H` and pressing **Add rectangle**; remove
   a selected one with **Remove selected rectangle**. The page preview draws
   each queued rectangle as an opaque black box.
4. Read the consequence text, then tick the explicit confirmation checkbox.
   The run button stays disabled until you confirm (a dry run needs no
   confirmation).
5. Press **Redact permanently**. Work runs on the shared background job
   manager with progress and cooperative **Cancel**; the result panel shows
   the summary, output path and warnings.

All controls are keyboard reachable with accessible names and every visible
string comes from the string bundle.

## Permanent whiteout hook

Annotation tools can turn a removable whiteout into permanent removal by
calling the exported engine function
`mpdfu_engine::apply_permanent_whiteout(document, page, page_box)`. It takes
the same page-space box as the redaction job and runs the identical
pipeline. An *unapplied* whiteout remains an ordinary, removable annotation;
only the explicit permanent action goes through this function. The hook is
covered by a test in `crates/mpdfu-editing/tests/redaction.rs`.

## Limits and non-goals

- Redaction is destructive and global hidden-data scrubbing removes
  annotations, attachments, metadata, outlines, forms and optional-content
  layers from the entire document.
- Text reconstruction is best effort for unusual text operators and
  encodings; targeted content is always removed even when an outside span
  cannot be reconstructed.
- Redaction does not rewrite digital signatures; a signature will no longer
  validate after redaction.
- This is local software: no network, no upload, no telemetry, and no
  reliance on any external PDF service.
