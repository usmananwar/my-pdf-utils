# Reader: viewing PDF, ePub, and comics

The Reader is the offline viewing workspace for documents. It is a GUI
feature (there is no reader CLI verb); its logic lives in the
`mpdfu-reader` domain crate and the `reader` screen of the GUI.

Everything happens on local files: opening a document, rendering a page,
searching, building thumbnails, and preparing a print job perform **zero
network operations**. The only network-capable action is an explicit click
on an external web link, which hands the already-validated address to the
operating system's default browser and nothing else.

## Supported formats

| Format | Support | Notes |
| --- | --- | --- |
| PDF 1.0-2.0 | Full viewing | Opened through the shared engine; password-protected files prompt for the password. |
| ePub (EPUB 3, common EPUB 2) | Reading view | Unprotected, reflowable books: chapter/TOC navigation, text search. |
| CBZ (ZIP comic) | Page viewing | Image pages in natural file-name order (PNG, JPEG, WebP, BMP, TIFF). |
| CBR (RAR comic) | Recognised, refused | See "CBR status" below. |
| Encrypted/protected ePub or comic | Refused | Clear message; no password is tried and no decryption is attempted. |

Opening is decided by content first: a PDF header opens as PDF, a ZIP
container is an ePub when named `.epub` and a comic otherwise, and a RAR
container is a comic archive. A `.cbr` file that actually contains ZIP data
is reported as a naming mismatch instead of being silently read as CBZ.

### PDF details

- Versions 1.0 through 2.0 are accepted; the engine reports the version in
  the reader header.
- Password-protected PDFs show a password field. A wrong password reports
  "the password was not correct" and can be retried. Passwords are never
  stored in the session, settings, or logs.
- Pages render at the requested zoom through the engine's pure-Rust
  rasteriser, bounded by the engine's per-side and total pixel caps. Very
  large pages at very high zoom are refused with a message instead of risking
  memory exhaustion.
- View rotation (0/90/180/270) is a display transform only: the opened
  document and the file on disk are never modified.

### ePub details

- The container is parsed from `META-INF/container.xml`, the package
  document, and the spine. The table of contents comes from the EPUB 3
  navigation document or the EPUB 2 NCX.
- Chapters are shown as readable text (headings and paragraphs preserved),
  with chapter navigation and text search across the book or the current
  chapter.
- Protection is detected, never bypassed: encrypted ZIP entries, rights
  files, and `META-INF/encryption.xml` entries covering anything but
  embedded fonts are rejected. Font obfuscation alone is not DRM (the text is
  still readable), so such books open and the obfuscated fonts are simply not
  used.
- Fixed-layout or image-only books with no readable text chapters are
  reported as having no readable text instead of showing blank pages.

### Comic details

- CBZ pages are listed by natural name order (`page2` before `page10`) and
  read on demand, so a large comic does not load into memory at once.
- Encrypted ZIP entries are refused with a clear message.
- Metadata files (`ComicInfo.xml`, thumbnails) are ignored; only decodable
  image extensions become pages.

### CBR status

CBR is a RAR archive. This build has **no RAR decoder**: no permissively
licensed RAR implementation is available, and the existing restricted-license
and copyleft decoders cannot be linked under this project's dependency
policy. The reader therefore recognises RAR content and refuses it with an
explanation - it never renames it, never treats it as ZIP, and never
extracts it with a proprietary tool. Convert the archive to CBZ (ZIP) with a
tool you trust to read it here.

## Reading

- **Layouts**: single page, continuous (a scrollable window of pages around
  the current one), and fullscreen. Switching layout, zoom, or rotation keeps
  the current page and scroll position; the document is not reloaded.
- **Zoom**: fit page, fit width, fit height, and discrete levels from 25% to
  800%. Rendering happens at the resolved zoom, capped by the engine.
- **Rotation**: rotates the view clockwise or counter-clockwise. Thumbnails
  and highlight overlays follow the rotation; the file never changes.
- **Page navigation**: previous/next buttons, page indicator, and keyboard
  keys (below).
- **Thumbnails**: a PDF thumbnail strip generated progressively in small
  batches (two per frame) for a window of pages around the current page.
  A 2,000-page document is usable: only visible pages are requested, and the
  texture cache is bounded. Click a thumbnail to jump; thumbnails reflect the
  view rotation.
- **Outline**: the document's bookmark tree with expand/collapse; entries
  with a resolved destination jump to that page. Entries whose destination is
  broken stay visible but cannot be followed.
- **Links**: the links panel lists the current page's link annotations.
  Internal links jump and are recorded in back/forward history. Links to
  another local file open it as a tab when the file exists. External links
  are handed to the OS browser only when clicked. Broken targets show the
  reason (missing file, unsupported action, missing page).

## Search

Search is literal text (no regular expressions) with these options:

- **Match case** - on/off (off by default).
- **Whole word** - only matches surrounded by non-word characters.
- **Current page only** - restrict to the visible page/chapter.

Results show a match count and a result list; next/previous move the
selection and jump to the match. In PDFs, matches are highlighted on the
rendered page (the overlay follows view rotation). The match cap is 5,000
entries; the counter shows `N+` when the cap is reached.

Search reads text from simple PDF content streams, the same text the engine's
text search sees. PDFs that draw text as vector shapes, use custom font
encodings without a usable mapping, or are scans without an OCR text layer
may return no matches even though the text is visible. Running OCR on a scan
first (the OCR feature) adds a searchable layer.

## Printing

The print dialog offers a page range (`1-3,5,7-`), copies, orientation, and
paper size.

- **PDF**: the selected pages are extracted into a new temporary PDF, rotated
  to the requested orientation when it differs from the page, and handed to
  the OS print path. The source file is untouched.
- **ePub**: the selected chapters are rendered to a print PDF through the
  existing offline printer pipeline, then the same page-range/orientation
  preparation is applied. Reflowable books have no fixed pages, so the page
  range selects **chapters**.
- **CBR/CBZ printing is not required and not supported**: the reader reports
  that comics cannot be printed instead of printing something unexpected.

The OS owns the final dialog:

- **Windows**: the shell `Print` verb of the registered PDF handler is
  started; that handler shows its print dialog. Copies in the dialog are the
  handler's.
- **macOS/Linux**: the job is submitted with `lp`, passing copies and the
  chosen paper. `lp` submits to the print system directly; an interactive
  dialog is not available from a non-GUI helper.

The temporary print PDF is written under the runtime temp directory with a
process-unique name and is not part of the document or the session.

## Session restore

Restore is **on by default**. The reader remembers the last open tabs with
their per-tab page, zoom mode, rotation, and layout in the GUI settings file
(`gui-settings.json` in the config directory, written atomically). Turning
"Restore last session" off stops restoring; "Clear remembered session"
forgets the remembered tabs. Snapshot entries are bounded (32 tabs, valid page
ranges) and invalid entries are dropped on load.

## Keyboard and accessibility

| Key | Action |
| --- | --- |
| Right arrow / Page Down | Next page (or chapter) |
| Left arrow / Page Up | Previous page (or chapter) |
| `+` / `=` | Zoom in one level |
| `-` | Zoom out one level |
| `R` | Rotate the view clockwise |
| Tab / Shift+Tab | Move focus through controls |
| Enter / Space | Activate the focused control |

Shortcuts are ignored while a text field has focus, so typing in the search or
password box never pages the document. Icon-only buttons carry accessible
names (widget info), controls use the theme's focus stroke, and all reader
text comes from the English string bundle (`TextId`) - there are no
hardcoded UI strings. The reader follows the shell's light/dark theme, whose
contrast is tested in the GUI theme tests.

## Known limitations

- PDF text search and link extraction work on simple content streams; text
  drawn as outlines or through exotic font encodings is not searchable.
  Highlights for pages with a non-zero crop-box origin are approximate.
- ePub is shown as reflowed plain text, not styled layout: images, CSS, and
  fixed layout are not rendered. Search highlights are shown in the result
  list rather than inline in the text.
- CBR is refused (see above); protected archives are refused without any
  decryption attempt.
- Comic page decoding depends on the supported image formats; unknown image
  types are skipped at open.
- Printing depends on the platform print path; a headless machine has no
  printer and the submit command reports that.
- Cross-document back-navigation returns within the current document; going
  back across a newly opened document means switching its tab.

## Manual verification checklist

Automated: `cargo test -p mpdfu-reader` (formats, password flow, search
options, rotation non-destructiveness, links, thumbnails on a 2,000-page
generated fixture, session restore, print planning and command construction)
and the GUI reader tests (headless rendering, texture cache, highlight
mapping, keyboard paging).

Manual, per platform (release gate; not claimed as run here):

1. Open a PDF, zoom through fit page/width/height and 25-800%, rotate
   0/90/180/270, switch single/continuous/fullscreen - position is kept and
   the file's modification time does not change.
2. Open a password-protected PDF: cancel, retry wrong, then unlock with the
   right password.
3. Search with case/whole-word/current-page combinations and step through
   matches; check the count and the highlights.
4. Follow an internal link, use Back/Forward, follow a link to another local
   document, and a broken one (message shown).
5. Open a generated ePub: TOC jump, chapter next/prev, search.
6. Open a generated CBZ: page next/prev; try a CBR: the refusal message
   appears and no file changes.
7. Print a PDF and an ePub chapter through the OS path: page range, copies,
   and orientation arrive in the dialog/queue; cancel works. Confirm comics
   report the documented refusal.
8. Restart the application: remembered tabs reopen with their page/zoom.
   Turn restore off and restart: they do not.
9. Keyboard-only pass: reach every control with Tab, activate with
   Enter/Space, and use the page/zoom/rotate shortcuts.
