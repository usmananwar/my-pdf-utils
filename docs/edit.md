# In-place PDF editing

The Edit workspace changes a PDF page in place. It is a page-layout editor,
not a word processor: text runs, images, and simple vector objects are moved,
resized, restyled, inserted, cut/copied/pasted, or deleted on a fixed canvas.
Nothing around an edited object reflows or shifts. Every operation rewrites
only the exact content-stream bytes that draw the selected object, so the
surrounding content is byte-identical and renders pixel-identically on reopen.

The implementation is split across three layers:

- `mpdfu-engine` owns the PDF bytes. Its `editing` module inspects page
  objects, applies surgical content-stream edits and structural page-box
  changes, embeds fonts, extracts embedded images, and returns reversible
  transactions.
- `mpdfu-editing` owns the session model: commands, undo/redo checkpoints,
  explicit save semantics, notices, and feature-inventory loss reporting.
- `mpdfu-gui` owns the `Edit` mode of `screens/editing.rs`: preview, object
  selection, tools, properties, geometry, save/confirmation, and progress.

There is deliberately no new CLI verb. Editing is interactive; the engine and
domain APIs are available to other frontends, but the CLI contract is unchanged.

## Opening a document and the working copy

Choose a local PDF (and a password, if required) in the Edit workspace and
select **Open for editing**. The file is opened through the shared engine and
kept in memory as a working document. Nothing is written to disk by an edit.
An unsaved-changes marker appears as soon as a command is applied, and each
open document tab keeps its own session, selection, page, zoom, and undo
history; switching tabs never mixes histories.

Rendered previews come from the engine rasterizer applied to the *working*
document, so the preview shows the edits that will be saved, not overlay
markers that disappear on save. The preview is recomputed when the document or
page changes and can be refreshed manually.

## Supported objects and operators

One object in the object list maps to one independent drawing block:

| Kind | Recognised operators | Editable actions |
| --- | --- | --- |
| Text | one `BT`..`ET` block using `Tj`, `TJ`, `'`, `"`, with `Tf`, `Tm`, `Td`, `TD`, `T*`, and colour operators | edit text; change font family/style/size/colour; move; resize; delete; cut/copy/paste |
| Image | an image `XObject` drawn with `cm` + `Do` (`/Subtype /Image`, `DeviceGray`/`DeviceRGB`, 8 bits) | insert; move; resize; delete; extract original bytes |
| Shape | a painted path using `re`, `m`, `l`, `c`, `h` followed by a paint operator (`S`, `f`, `B`, ...) | select; move; resize; delete |

Positions are in unrotated page-space points with the origin at the lower
left. Approximate bounding boxes are estimated from the operators (text widths
use standard-font average metrics), which is enough for selection handles and
hit testing; it is not a substitute for exact font metrics.

### Documented limits

- **No reflow and no style inheritance.** Moving or restyling one run never
  moves another run or changes its font. Each run keeps its own recorded font
  and size until explicitly edited.
- Text inside form `XObject`s and inline images are left untouched. Text using
  Type 0/CID fonts, custom encodings (including encoding dictionaries with
  `Differences`), unresolved fonts, or non-ASCII bytes without a verified
  WinAnsi/Unicode mapping is shown as read-only with a reason. Edit attempts are
  refused before the content stream or font resources are changed. Simple
  WinAnsi-compatible Type 1 and TrueType runs remain editable.
- Existing vector editing is limited to the simple path operators above.
  Complex clipping paths, shading, patterns, transparency groups, and
  appearance streams are preserved but not editable through this workspace.
- Text is written with `WinAnsi` escaping. Characters outside that repertoire
  are rejected without changing the document; non-ASCII text also requires a
  verified WinAnsi mapping on the selected font. Non-Latin scripts therefore
  are not supported by this editor. Moving, resizing, or deleting a run keeps
  its original encoded content bytes; only an intentional text replacement
  writes a new WinAnsi string.
- Restyling a text block keeps its position and replaces its font/size/colour
  operands. A block that combines several text-showing operators is treated as
  one run: editing its text collapses it to the first operator, which is
  reported in the notices.

## Cut, copy, and paste

Cut removes the selected text runs and keeps their plain text, reported font
family, and font size on a workspace clipboard. Copy keeps the same data
without removing anything, and paste inserts the copied text as new text boxes
at the current X/Y placement, offsetting successive runs slightly. The
clipboard belongs to the workspace (not to a single tab), so text can be
copied in one open document and pasted into another. A base-14 family name
read from the original font dictionary is reused directly, preserving its
metrics; a resource-local font name has no family meaning outside its page, so
it is substituted through the documented deterministic rule and reported as a
notice.

## Fonts and substitution

Inserted or restyled text uses one of three sources, in this order:

1. **Base-14 standard fonts** — Helvetica, Times, and Courier, with regular,
   bold, italic, and bold-italic variants selected by family and style. These
   need no embedding and are always available.
2. **System TTF fonts** — discovered at runtime from the operating system font
   directories (and the current user's font folders). A readable TrueType file
   is embedded in full as a simple TrueType font with a `FontFile2` stream, a
   WinAnsi encoding, and real advance widths read from the font. Family labels
   are the font file stems, so they are best-effort names. A matching bold or
   italic face is selected from installed variants when available. Italic may
   use a documented shear when no italic face exists, and the notice reports
   this synthesis; bold is never claimed
   when only a regular face is available and falls back to a deterministic
   base-14 styled font with a visible substitution notice.
3. **OpenType/CFF (`.otf`) or an unknown family** — substituted with a
   deterministic base-14 family, selected from a stable sum of the requested
   family name. The same request always maps to the same substitute on every
   run and across runs in a document.

Substitution is never silent. The transaction reports the requested family,
the family actually used, and the style; the GUI shows it in **Notices and
warnings**, and it is also included in the save summary. Text that cannot be
encoded is rejected rather than silently replaced. No font asset is bundled
with the application: only installed system fonts and the base-14 fonts are
used.

## Scanned pages and outlined text

A page with no text operators is inspected before it is offered for text
editing. Detection is deliberately conservative:

- if a single image covers most of the visible page, it is marked **image-only**
  and the workspace shows: *"This page has no text layer. It looks like a scan
  or image; use the OCR or image tools instead of editing text here."*
- if the page contains many small, separately painted curved paths, it may be
  marked **outlined text**. A high count of rectangles/straight vector paths
  alone is not enough. This heuristic can miss unusual outlines and may still
  flag dense curved artwork; it does not prove that the paths are text.

Outlined paths have no editable text layer. If the paths are lettering,
rasterizing the page and then using OCR may recover text; ordinary vector
graphics should instead be edited with a vector tool. Scanned image pages
continue to point to OCR/image tools.

Such pages are never rewritten by a text edit, so a missing text layer cannot
corrupt the file. The message is a plain-language notice, not an exception.

## Page geometry and extraction

The geometry panel changes page structure, not content:

- **Page width/height** set `MediaBox`.
- **Margin** insets a new `CropBox` inside the media box.
- **Rotation** sets `/Rotate` to an absolute, normalised value.
- **Portrait/Landscape** swap the width/height fields before applying.
- **Apply to** selects the current page or every page.

All changes are structural and reversible. Every requested box is validated
before any page mutation, so an invalid CropBox cannot leave a partial
MediaBox change. Applying geometry to multiple pages is staged and committed
as one command. After saving, the boxes and
rotation reopen exactly as set; a 90/270-degree rotation swaps the effective
display width and height reported by inspection.

The same panel can extract the listed pages into a new single-document file,
and extract every embedded image into a chosen folder. Images preserving a
native file format keep their original bytes (`DCTDecode` becomes `.jpg`,
`JPXDecode` becomes `.jp2`); Flate-encoded images are decoded and re-encoded as
`.png`. Unreadable image streams are counted and skipped with a note rather
than failing the whole document.

## Undo and redo

Every command produces a transaction holding the before/after bytes of only
the pages it touched, plus any geometry values it changed. Undo replays the
before state and redo replays the after state, so checkpoints are byte-exact.
The session keeps at least 50 steps (64 by default) per document and clears the
redo stack when a new command is applied. Undo/redo are available from the
toolbar and from `Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y`, and the history survives
switching between document tabs. Memory use is bounded because a checkpoint
stores changed spans, not a copy of the whole document.

## Save semantics

- Editing changes only the in-memory working copy. The input file keeps its
  original bytes until an explicit save overwrites it.
- **Save As** writes a copy to the chosen path through the runtime atomic
  writer. An existing target is refused unless overwrite is enabled.
- **Save / Overwrite input** requires the *"I understand the input file will be
  replaced"* confirmation checkbox. Without it the action is refused and the
  input stays untouched.
- Saves are staged to a temporary file in the target folder and atomically
  renamed, so a failed write leaves the previous target intact.
- A background save uses the detached document revision captured when the job
  starts. If the user edits again before completion, only that snapshot is
  saved; the newer active revision remains dirty. Saves check for cancellation
  after serialization and before the atomic commit. Image extraction stages
  its outputs, checking between pages and image writes and before committing
  them. Page extraction checks cancellation while preparing retained pages and
  immediately before the atomic output commit.
- The save summary reports unavoidable losses by comparing the feature
  inventory (outlines, annotations, form fields, attachments, title) with the
  one captured at open. Unchanged features are preserved by the engine.
- If the source was encrypted, a saved copy is written **unencrypted** and the
  summary warns about it. Re-encryption belongs to the security domain.

## Keyboard and accessibility workflow

The object list, page-thumbnail strip, and every numeric field are normal
focusable widgets with accessible names from the English bundle. A complete
edit can be done without the mouse: select an object from the list, type its
text or placement values, and use the movement buttons; `Ctrl+Z`/`Ctrl+Shift+Z`
undo and redo. Clicking the preview canvas selects the object under the pointer
as a convenience; selected objects also expose a draggable corner resize
handle. Preview and difference/image widgets carry AccessKit names.

## Offline and privacy

Editing is local and offline. It reads local PDFs and locally installed font
files only; it never contacts a network, sends telemetry, or downloads fonts
or assets. No proprietary or unlicensed font is shipped with the project.
