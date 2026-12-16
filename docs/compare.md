# Visual PDF comparison

`my-pdf-utils` can compare two PDF documents page by page and list the
differences it finds: changed regions on a page, pages whose sizes differ,
pages that exist in only one document, and documents with different page
counts. The comparison is visual - it looks at rendered pages - and it runs
entirely on your computer.

This guide covers the Compare workspace in the desktop app and the exact
detection parameters behind it.

## Where to find it

- **Desktop app:** open the **Edit & Redact** screen from the side navigation;
  the Compare workspace is at the top.
- **No CLI verb:** interactive visual comparison is a GUI feature. The JSON and
  CSV report export described below is the scriptable part.

## Using it

1. Enter the **left document** and the **right document** paths (either order;
   the left document is treated as the reference in labels and reports).
2. If a document is password protected, enter its password in the matching
   password field. The two documents may use different passwords. A wrong or
   missing password is reported as a password error before any page is
   compared.
3. Press **Compare**. The comparison runs in the background: the page counter
   advances once per aligned page and **Cancel** stops it at the next page
   boundary. The documents are only read - the inputs are never modified.
4. When the run finishes, the views and the difference list appear. Starting
   another comparison replaces the previous result.

## Views

Both views show the same aligned page index and share page navigation and
zoom, so switching views never reloads the documents or re-renders the page.

- **Side by side** - the left page and the right page next to each other,
  each labelled with its file name. When a page exists in only one document,
  the missing column says so (for example "Only in the right document").
- **Overlay** - the left page with the right page drawn on top. The
  **overlay opacity** slider controls how strongly the right page covers the
  left one (0% = left only, 100% = right only), which makes shifted content
  easy to spot.

Difference regions are outlined on the rendered page: a thin warning outline
for every region and a thicker highlight for the region selected in the list.

## The difference list

Every entry is selectable and jumps both views to its page (and highlights
its region when it has one):

- **Page count** - shown when the documents have a different number of pages,
  with both counts.
- **One-sided page** - a page index that exists only in the left or only in
  the right document.
- **Page size** - a page pair whose exact point sizes differ, with both sizes.
- **Render error** - a page pair that could not be rendered; the reason is in
  the report.
- **Region** - one qualifying pixel-difference region with its bounding box
  (in rendered pixels).

If nothing is listed, the documents are identical at the compared level: same
page count, same page sizes, and no qualifying pixel regions.

## Exporting a report

After a comparison you can write the difference report to a local path
(`.json` for the complete structured report, `.csv` for one flat table with a
fixed header). The file is written atomically through the runtime's local
writer, so a failed write never leaves a partial report. Exports are local
files only - there is no network access anywhere in the application - and the
export path is refused when it resolves to either compared document.

## How differences are detected

All parameters are fixed and recorded in every report:

1. **Rendering.** Both pages are rendered at **150 dpi** in sRGB color as
   RGBA8 pixel buffers through the shared document engine. Pages are aligned
   by page index (page 1 with page 1, and so on).
2. **Pixel difference.** A pixel counts as different when **any RGB channel
   differs by more than 16/255** (alpha is ignored; the page background is
   opaque white).
3. **Clustering.** The difference mask is dilated by **4 px**, so differing
   pixels within **8 px Chebyshev distance** are merged into one cluster, and
   connected components are labelled on the dilated mask. Isolated noise
   therefore stays separate and small.
4. **Qualifying regions.** Each component becomes one region whose bounding
   box is computed from the original differing pixels. A region qualifies
   only when its bounding box is at least **20 x 20 px**. Regions are
   reported top-to-bottom, then left-to-right, with their differing-pixel
   count and largest channel difference.

### Page count and page size (exact)

Page counts and page sizes are compared **exactly, without tolerance**:

- The page count of each document is reported as-is; pages beyond the shorter
  document are listed as one-sided.
- Page size is the engine's effective displayed size in PDF points (crop box
  if present, else media box, with width and height swapped for 90/270 degree
  rotation). Any difference, however small, is listed.
- Pages whose sizes differ are not pixel-compared: their content is not
  positionally comparable, so the exact size entry is the report.

## Acceptance measurement

The comparison is tested against a generated corpus with planted differences
(text change, color-block change, moved shape, image change). Ground truth is
the geometry the test draws, never the detector's output:

- **IoU** (intersection over union) of two bounding boxes is
  `intersection area / union area`, in `0.0..=1.0`. A detected region matches
  a planted region when `IoU >= 0.5`.
- **Recall:** 100% of qualifying planted differences must be matched.
- **False positives:** detected regions matching no planted region must stay
  at or below 10% of all detected regions.
- **Identical documents** must produce zero region differences.

Additional tests cover page-count and page-size mismatches, one-sided pages,
noise below the thresholds, encrypted inputs, progress/cancellation, a
120-page run, and JSON/CSV export parsing.

## Known limits

- Comparison is **visual and page-region based**: it does not track semantic
  or word-level changes, and it cannot say *what* changed inside a region.
- Antialiasing and small rendering differences can be flagged, especially at
  region edges.
- Thin or sparse changes (a one-pixel line, a small dot, a glyph stroke below
  the minimum region size) can fall below the thresholds and be missed.
- Text content, annotations, links, forms, metadata, and bookmarks are not
  compared.
- Protected inputs need their password; comparison never bypasses protection.
- Very large pages are bounded by the engine's render size caps.

## Errors

Failures use the shared error taxonomy: a missing or unreadable input exits
with code 3, a wrong or missing password with 4, an unsupported or corrupt
document with 5, and a cancelled comparison with 8. The app shows a
plain-language cause and a next action for each.

## Privacy

Everything happens on your computer: documents are opened locally, the
comparison runs in-process, and reports are written only where you choose.
There is no account, no cloud, and no telemetry.
