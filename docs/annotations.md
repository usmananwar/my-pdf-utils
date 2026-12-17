# Annotation tools and annotation inventory

The desktop GUI's **Edit & Redact** screen hosts an **Annotate** workspace for
authoring and reviewing standard PDF annotations. Everything runs locally on
the open file; there is no network access, no account, and no upload.

## What is created

Every tool creates a real PDF annotation dictionary in the page's `/Annots`
array with a normal appearance stream. Nothing is painted into the page
content stream. That makes annotations removable and editable until a whiteout
is explicitly made permanent.

| Tool | PDF object | Properties |
| --- | --- | --- |
| Note | `/Text` | author (`/T`), date (`/M`), text (`/Contents`) |
| Stamp (built-in) | `/Stamp` | label/name, size, opacity, placement |
| Stamp (custom text or image) | `/Stamp` | caller text or a local PNG/JPEG, size, opacity, placement |
| Highlight | `/Highlight` | colour, opacity, text anchor, `/QuadPoints` |
| Underline | `/Underline` | colour, opacity, text anchor, `/QuadPoints` |
| Strikethrough | `/StrikeOut` | colour, opacity, text anchor, `/QuadPoints` |
| Pencil | `/Ink` | stroke colour, width, opacity, `/InkList` |
| Rectangle | `/Square` | stroke/fill colour, width, opacity |
| Ellipse | `/Circle` | stroke/fill colour, width, opacity |
| Line | `/Line` | stroke colour, width, opacity, optional line endings |
| Arrow | `/Line` | open arrow ending (`/LE`), stroke colour, width, opacity |
| Whiteout (unapplied) | `/Square` | white fill, removable, undoable |

Built-in stamp labels are drawn locally (for example `Approved`, `Draft`,
`Confidential`, `Reviewed`, `Final`); they are not taken from any third-party
asset. A custom image stamp is read from a local path and embedded as an image
XObject in the appearance stream.

## Opening and placing annotations

1. Open a document in the Annotate workspace (and enter a password if the PDF
   is protected). An unprotected working copy is kept in memory; the input is
   never overwritten.
2. Choose a tool in the palette and set the author, contents, colour, fill,
   opacity, and stroke width.
3. Place it either by dragging/clicking on the rendered page preview, or by
   entering the page number and X/Y/width/height in the numeric fields. The
   numeric fields are the keyboard alternative: every tool is fully usable
   without a mouse. The preview, the inventory list, the X/Y/width/height
   geometry fields, the tool buttons, the stamp source modes and their
   conditional fields, the colour rows, the page/zoom and opacity/width
   fields, the inventory filters, the edit/geometry rows, and the action
   buttons expose AccessKit names, and all of them are reachable by Tab. The
   GUI tests assert those names, roles, and selection states against the
   headlessly generated AccessKit tree; a screen-reader pass with the OS
   accessibility API remains a manual check.
4. Press **Add annotation**. The new annotation appears in the inventory and
   as an outline marker on the preview while it is unapplied.

Click placement gives notes and stamps a default size; dragging is used for
rectangles, ellipses, lines, arrows, whiteouts, and freehand ink. After a
mouse placement, the numeric fields are refreshed so they can be fine-tuned
before committing. Freehand drags keep every sampled point, so the resulting
`/InkList` follows the drawn path rather than a synthetic straight line.
Lines and arrows store their actual drag endpoints in the standard `/L` array.

A drag that is perfectly straight along one axis yields bounds with zero
width or height. Those bounds are inflated symmetrically to a minimum extent
of 1 point (`MIN_ANNOTATION_EXTENT`), while the sampled stroke points are
kept exactly as drawn, so an ink annotation's `/Rect` always has positive
dimensions and move/resize has a safe denominator. The same minimum applies
to the engine's own freehand bounds and to the draft built from the numeric
fields.

Rectangles are also checked at the precision the file actually stores: PDF
coordinates are written as 32-bit floats, so a box that is still positive in
64-bit arithmetic but whose corners merge once rounded (for example `1.0` and
`1.0000000000000002`, or a width of `1e-6` at a coordinate of one million) is
rejected by add, move, and resize with a clear error instead of being stored
as a zero-width `/Rect`. Every saved `/Rect` therefore keeps a positive width
and height.

Placement and the preview markers use a transform that honours the page's
`/CropBox` origin and `/Rotate` value (0, 90, 180, or 270 degrees). Mouse
coordinates are mapped into PDF page points through that transform, and the
same transform draws the existing annotation outlines, so placed annotations
land where they were drawn even on cropped or rotated pages.

## Text markup anchoring and its limits

Highlight, underline, and strikethrough anchor to **actual selectable text**.
Enter a phrase (and, optionally, which occurrence) in the markup fields; the
engine searches the page's content operators, computes a text rectangle, and
writes it as `/QuadPoints`. Every occurrence on every text line is found: a
previous match or a line break does not hide later occurrences. The annotation
rectangle is derived from its quads. Anchors survive save/reopen, and
unredacted text remains searchable and copyable.

The search is deliberately best effort. It understands simple `Tj`, `TJ`, `'`
and `"` operators, assumes a WinAnsi-compatible encoding, and ignores text
inside form XObjects. Rotated text, outlined text, complex font encodings, and
split glyph runs may produce an approximate anchor or no anchor at all. When
the phrase cannot be found, the tool reports an error instead of placing a
markup annotation at a guessed location. If exact anchoring matters, verify the
row in the inventory and the preview marker after placing it.

## Inventory, review, and local export

The inventory lists every annotation in page order with type, page, author,
date, and a short summary. You can filter by type, page, author substring, and
text substring; jump to an annotation's page; edit its contents; and delete it.
Delete and every other unapplied edit are undoable and redoable with the
Undo/Redo buttons.

**Export inventory** writes the currently filtered rows to a local `.csv` or
`.json` path through the atomic local-write API. No other destination is
supported and no network call is made.

## Whiteout: unapplied versus permanent

A whiteout starts as an ordinary, removable white `/Square` annotation. It can
be selected, moved, resized, deleted, and undone like any other annotation,
and it never removes underlying content by itself.

**Apply whiteout permanently** is different and destructive. It requires the
explicit checkbox confirming the consequences, and it routes through the same
true-redaction pipeline as the CLI/GUI redact tool:

- the affected page is rasterised at high resolution and the covered region is
  painted opaque black;
- the page's original content stream, fonts, and image objects become
  unreachable and are removed by garbage collection;
- every annotation in the document is removed, along with document-level
  metadata, attachments, outlines, forms, and optional-content layers;
- text on the redacted page is no longer searchable, selectable, or copyable;
  unredacted pages keep their text.

After a permanent apply, no whiteout annotation remains (consistent with
redaction semantics), and the undo history is cleared because the change
cannot be reversed. The run is backgrounded with progress and cancel. Cancel
or failure leaves the input untouched and writes no partial output.

## Saving, signatures, and page operations

**Save** writes an annotated copy to the planned `*-annotated.pdf` path or to
an explicit output path. An existing output is refused unless **Overwrite** is
checked, and **Dry run** plans without writing. The input is never used as an
output.

Standard annotations survive save/reopen and page-preserving operations that
keep their page objects (such as page rotation, extraction, and insertion) with
their subtype, rectangle, colour, opacity, author, date, contents, appearance,
quad points, and ink strokes intact.

Adding or editing annotations invalidates any existing digital signature;
the security/signing workflow should be rerun afterwards. Flattening a
document may exclude annotations depending on the flatten settings, so verify
the result before distributing it. If the source was encrypted, the saved copy
is written unencrypted and the operation reports that warning; re-encryption
belongs to the security domain. Permanent whiteout uses the same pipeline and
therefore carries the same signature and encryption consequences.

The inventory's move/resize controls change the annotation rectangle and scale
all dependent geometry with it: line endpoints (`/L`), text-markup quads, ink
strokes, polygon vertices, and the appearance stream. A rejected edit (for
example a non-finite coordinate or an out-of-range colour) leaves the
annotation unchanged and reports a clear error. Editing never divides by zero:
if an existing annotation was stored with a degenerate rectangle (zero width
or height, or non-finite coordinates, as some producers write), the affected
axis maps by translation instead of scaling, and every number written back to
`/Rect`, `/InkList`, `/QuadPoints`, `/Vertices`, `/L`, and the appearance
stream is checked to stay finite, so NaN or infinity cannot reach the file.

## Limitations

- Text markup anchoring is best effort for the simple content operators
  described above; complex text layouts are not guaranteed. In particular, a
  phrase split across separate text-show operators within one line may not be
  found.
- Editing geometry scales existing ink strokes and quads with the rectangle;
  it does not offer per-point editing of a stored stroke or quad set.
- Image-backed stamps keep their embedded image object when moved or resized;
  the viewer scales the appearance to the new rectangle.
- Permanent whiteout is destructive and removes all annotations in the
  document, not just the applied one.
- Inputs over the engine's size/parse limits are rejected with an actionable
  error rather than partially modified.
