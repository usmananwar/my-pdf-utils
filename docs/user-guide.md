# User guide

This guide walks through the GUI (`my-pdf-utils`) and points to the detailed
guide for each area. The CLI equivalent is in [cli.md](cli.md).

## The shell

- **Home** shows recent documents and every registered tool grouped by
  domain.
- **Tabs** hold documents and workspaces. Open files with the in-app file
  picker (`Ctrl+O`), drag and drop, recent files, or by passing paths on the
  command line. `Ctrl+W` closes a tab; a modified tab asks before discarding.
  `Ctrl+Tab`/`Ctrl+Shift+Tab` switch tabs, and tabs can be reordered.
- **Command palette** (`Ctrl+K`) lists every command grouped by domain and
  filters as you type.
- **Menu bar** groups File, View, Tools and Help. Help contains the keyboard
  shortcut list, the privacy statement and About (version/build).
- **Background jobs** run long operations on worker threads with progress and
  a cancel button; the UI stays responsive.
- **Settings and recent files** are stored per user and restored at startup.
- **Errors** are shown as plain-language dialogs with the affected file, a
  suggested next step and a copyable technical section.

The interface language is English; numbers, dates and file sizes follow the
operating-system locale.

Keyboard: `Ctrl+O` open, `Ctrl+K` palette, `Ctrl+W` close tab, `Ctrl+Tab`
next tab, `Alt+Home` home, `F1` shortcuts, `Escape` closes dialogs with the
safe action focused.

## Reading documents

The reader workspace opens PDF, ePub, CBZ and CBR documents offline. It offers
page navigation, zoom/rotation, search with highlights, links, thumbnails and
session restore. CBR comics are read through a local bsdtar/libarchive helper
(system tar on Windows/macOS, bundled bsdtar in the Linux packages); protected
ePub/comic containers are rejected without decryption attempts. Printing from
the reader is covered in [reader.md](reader.md).

## Pages and documents

The page tools cover inspecting a document, merging, splitting by page,
size or bookmarks, extracting page ranges, rotating pages and interleaving
several documents. They are available as GUI screens and CLI verbs; the CLI
contract with all options is in
[`crates/mpdfu-cli/README.md`](../crates/mpdfu-cli/README.md).

## Forms

The forms workspace inspects AcroForm fields, fills text/checkbox/radio/combo
and list fields, imports and exports FDF/XFDF/JSON/CSV data, resets defaults,
flattens fields and annotations, creates/edits/deletes fields and sets the tab
order. See [forms.md](forms.md).

## Comparing documents

The compare workspace takes two documents (with optional passwords) and shows
side-by-side and overlay views with synchronised navigation, a difference list
and JSON/CSV report export. It is a visual comparison: text, annotation and
metadata differences are reported as regions, not as a semantic diff. See
[compare.md](compare.md).

## Insert tools

On the editing screen you can add watermarks (text or image), headers and
footers with placeholders, automatic page numbers, insert pages/images/web
links, and flatten forms, annotations and links. Batches, saved presets and
recent settings are supported. See [insert.md](insert.md).

## Compress and redact

- **Compress** applies `screen`, `ebook`, `printer` or a custom DPI/quality
  profile and previews the actual output size before running. See
  [compress.md](compress.md).
- **Redact** lets you draw page-space rectangles on a preview and permanently
  removes the underlying content after an explicit destructive-action
  confirmation. See [redact.md](redact.md).

## Annotate

The annotation workspace authors notes, text/image stamps, text markup,
freehand ink, rectangles, ellipses, lines, arrows and removable whiteouts. It
includes an inventory with filters, edit/delete, undo/redo, CSV/JSON export and
a permanent-whiteout action with confirmation. See [annotations.md](annotations.md).

## Edit pages in place

The edit workspace is an object-level page canvas: select and edit text runs,
images and simple vector paths; insert text or local PNG/JPEG images;
move/resize/delete; change fonts, colours and page geometry (boxes, crop,
rotation, orientation, margins); extract pages/images; undo/redo; Save As or a
confirmed overwrite. It does not reflow text and some fonts or scanned pages
are not editable as text. See [edit.md](edit.md).

## Protection and signing

The security workspace has three areas:

- **Protection**: inspect encryption and permissions, set AES-256 open/owner
  passwords and every standard permission, update permissions, or remove
  protection. See [encryption.md](encryption.md).
- **Sign**: manage the local passphrase-protected key store, import PKCS#12,
  generate self-signed identities, sign visible or invisible signatures, and
  choose reason/location/name. See [signing.md](signing.md).
- **Verify**: inspect every signature (integrity, trust, certificate and
  modification status), manage trust anchors and a local revocation list, and
  clear signatures with confirmation. See [signing.md](signing.md).

Everything is local: no timestamp authority, online certificate status,
hardware tokens or remote services.

## Batch

The batch workspace queues many documents and applies one non-interactive
operation to all of them, with per-item status, progress, cancellation and a
local JSON/text report. Failures never leave partial outputs. See
[batch.md](batch.md).

## OCR

The OCR workspace adds a searchable text layer to images and image-only PDFs
using the bundled local helper. Choose pages, languages, DPI and
orientation/deskew; only English data is bundled, and more languages are
installed from local packs. See [ocr.md](ocr.md).

## Create from images or a scanner

- **Images to PDF**: reorder PNG/JPEG/TIFF/BMP/WebP images, choose page size,
  orientation, margins, fit mode and optionally OCR.
- **Scan**: choose a local backend/device, resolution, colour and duplex mode,
  collect multiple pages, and optionally OCR. Scanner hardware is validated
  manually, not in CI. See [create.md](create.md) and
  [printing-scanning.md](printing-scanning.md).

## Convert documents

The Convert workspace turns a local PDF into an editable document
(`docx`, `xlsx`, `pptx`), `html`, `rtf`, plain `txt`, one image per page
(`png`, `jpg`, `tiff`) or an archival-style PDF/A file. It can add OCR for
scanned pages when a local helper is available. Conversion is best-effort
extraction and re-creation, not a visual copy: complex layout, charts, forms and
annotations are not preserved, and PDF/A conformance is not certified. See
[convert.md](convert.md).

## Printing to PDF

The virtual printer turns any application's print dialog into a PDF in your
output folder. It is an optional administrator install with platform scripts
and a manual hardware checklist; see [printing-scanning.md](printing-scanning.md).

## Where things are stored

Recent files, presets, OCR language packs, the key store and reader sessions
live under the per-user config directory (`%APPDATA%\my-pdf-utils` on Windows,
`~/.config/my-pdf-utils` on Linux/macOS by default; override with
`MPDFU_CONFIG_DIR`). Logs go under the platform log directory. Nothing is sent
anywhere; see [privacy.md](privacy.md).

## Getting help

- Press `F1` for the shortcut list.
- Offline docs are installed with the app; open `docs/index.md` from the
  install directory (Start Menu "Offline documentation" on Windows).
- Report bugs at <https://github.com/usmananwar/my-pdf-utils/issues> and
  vulnerabilities privately per [SECURITY.md](../SECURITY.md).
