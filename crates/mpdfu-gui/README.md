# mpdfu-gui

Desktop GUI frontend of `my-pdf-utils` (binary: `my-pdf-utils`), built on
`eframe`/`egui` 0.32 with the glow renderer and AccessKit enabled.

This crate owns the shell and the shared UX foundation: the window chrome,
workspace tabs, tool navigation, command palette, modal framework, file picker,
background-job bridge, error presentation, string bundle, locale formatting,
theme tokens, and the registration seam feature domains plug their screens
into. It does not implement PDF features - those live in the domain crates and
their own issues.

## Architecture at a glance

```
src/
  lib.rs           DOMAINS aggregation, --version/--help/--smoke-exit text
  main.rs          binary entry point (headless flags handled before any window)
  action.rs        Action intents pushed by views and screens
  app/             shell application (egui layer)
    mod.rs         Shell state machine, frame order, action dispatch
    shortcuts.rs   pure key -> action resolution
    dialogs.rs     Modal model, ModalStack, shared rendering
    palette.rs     command palette (grouped commands from DOMAINS)
    file_picker.rs in-app file browser (documented native-dialog fallback)
    views/         menu bar, home, tabs/document, navigation/jobs, status bar
  model/           toolkit-independent state machines, headlessly tested
    tabs.rs        TabSet: open/reorder/close/close-others/modified/per-tab state
    workspace.rs   TabSet + active main view, consistent fallback on close
    files.rs       supported types, deterministic open planning, .csv path lists
    recent.rs      recent files persisted through the runtime config layer
    settings.rs    GUI settings persisted with the runtime atomic writer
    jobs.rs        JobManager: worker threads, progress events, cooperative cancel
    errors.rs      MpdfuError -> plain-language report with technical detail
  screens/         ScreenView seam; one module per feature domain
  i18n/            TextId constants + embedded en.json bundle
  locale.rs        OS-locale number/date/time/file-size formatting
  theme.rs         original color/spacing/type tokens + WCAG contrast tests
  branding.rs      painter-drawn mark and glyphs (no image assets)
```

`Shell` is the whole GUI as a plain struct and `ShellApp` is the thin
`eframe::App` adapter, so the shell can be driven headlessly with
`egui::Context::run` in tests (no window or display needed).

## Screen registration seam

Domains declare screens as `mpdfu_runtime::ScreenSpec` values in their own
crate. They cannot depend on the GUI, so each domain has exactly one module in
`screens/` that pairs its specs with renderers:

1. A domain adds a spec to its `SCREENS` table (its own file).
2. `src/screens/<domain>.rs` registers it, e.g.
   `registry.register(*spec, |spec| Box::new(MyScreen::new(spec)))`.
3. Nothing else changes: no other domain, no shell code.

`screens/mod.rs` lists the domain modules once (the aggregation list). A new
*domain* therefore touches that list plus its own module. `default_registry()`
hosts any spec without a renderer with a shared placeholder, so navigation is
never incomplete while features land. The demo test in `screens/mod.rs` proves
that a screen can be added in a self-contained module and found, created, and
rendered through the public registry API.

Screens never mutate shell state directly. They receive a `ScreenContext`
(locale, active-document snapshot, action queue) and push `Action` values that
the shell dispatches after the frame.

## Create workspace

The conversion screen (`screens/conversion.rs`) hosts Create: an image-to-PDF
panel (ordering, page geometry, layout modes, optional local OCR, output
safety, summary preview) and a scanner panel (backend/device, settings,
multi-page collection, device refresh). Both run on the shared `JobManager`
with progress and cancellation, and all visible strings come from the English
bundle. See [docs/create.md](../../docs/create.md) for the workflow and
limitations.

## Compare workspace

The editing screen (`screens/editing.rs`) hosts the visual PDF comparison
workspace: two document paths with optional passwords, a background
`JobManager` run with progress and cancel, side-by-side and overlay views with
synchronized page navigation/zoom and an opacity slider, a navigable
difference list (regions, page-count, page-size, one-sided pages), and local
JSON/CSV report export. The detection parameters, acceptance measurement, and
limits are documented in [docs/compare.md](../../docs/compare.md); the compare
engine lives in `mpdfu-editing`.

## Insert workspace

The same editing screen hosts the Insert tools in a second workspace mode:
watermark (text or image), header/footer with placeholders, automatic page
numbers, inserting pages/images/web links, and flattening. The form is
frontend-neutral (`InsertForm` in `mpdfu-editing`), runs through the shared
`JobManager` with progress and cancel, supports batches, saved presets and
recent settings, and shows a parameter preview before running. The full guide,
including flatten semantics and limitations, is
[docs/insert.md](../../docs/insert.md).

## Compress and Redact workspaces

The same editing screen hosts two more workspaces. **Compress** offers the
four size/quality profiles, custom DPI/quality controls, an actual-output
page preview with before/after sizes, and a background run with progress and
cancel. **Redact** queues page-space rectangles over a page preview, draws
opaque boxes on them, requires an explicit destructive-action confirmation,
and runs the same engine job the CLI uses. Both build their job descriptions
from the same domain types as the CLI, so equivalent settings produce
equivalent documents. The offline guides are
[docs/compress.md](../../docs/compress.md) and
[docs/redact.md](../../docs/redact.md); the redaction deep-scan harness is in
`tools/verify/redaction/`.

## Annotate workspace

The **Annotate** option on the same editing screen authors standard PDF
annotations: notes, built-in or custom text/image stamps, text markup anchored
to real page text, freehand ink, rectangles, ellipses, lines, arrows, and
removable whiteouts. It provides a page preview with mouse placement plus
numeric keyboard alternatives, an inventory with filters/jump/edit/delete,
undo/redo, local CSV/JSON export, and a background permanent-whiteout action
with explicit destructive confirmation. The offline guide is
[docs/annotations.md](../../docs/annotations.md).

## Edit workspace

The **Edit** option on the same editing screen is a strictly in-place page
canvas. It lists the editable objects on the current page (text runs, image
placements, and simple vector paths), draws selection handles over a live
render of the working document, and offers mouse selection plus keyboard-first
numeric fields for every operation: edit/insert text, insert a local PNG/JPEG,
cut/copy/paste, move/resize/delete, font family/style/size/colour, page
boxes/crop/rotation/orientation/margins, page and image extraction, undo/redo,
and explicit Save As or confirmed overwrite. Each document tab owns its own
editing session and undo history. Save and extraction run through the shared
`JobManager`; font substitutions and non-editable-page guidance appear as
notices. All strings are `TextId` entries in the English bundle. The offline
guide is [docs/edit.md](../../docs/edit.md).

## Security workspace

The security screen (`screens/security.rs`) has three workspaces:

- **Protection** manages document protection: input/output paths, masked
  current and new open/owner passwords, an inspection of the current
  encryption version/revision and permission bits, checkboxes for every
  standard permission with plain-language explanations, AES-256 encryption,
  permission updates, and confirmed removal of protection.
- **Sign** manages local certificates and PAdES signing: key-store folder and
  passphrase, PKCS#12 import, self-signed generation (subject, validity, key
  algorithm/size), stored-certificate list/delete, input/output paths, page and
  rectangle (or an invisible signature), reason, location, signer name, and an
  appearance label. Signing runs on the shared `JobManager` with progress and
  cancel.
- **Verify** lists every signature with the shared status vocabulary
  (integrity, trust, certificate, modification), signer and validity details,
  trust-anchor and revocation paths, and the confirmed clear action.

Work is done through the same `mpdfu-security` requests the CLI uses, so
equivalent settings produce equivalent documents. Passwords and passphrases
are held in redacted secret types, never logged, and every string is a
`TextId`. The full guide is [docs/signing.md](../../docs/signing.md); the
encryption details remain in [docs/encryption.md](../../docs/encryption.md).

## Batch workspace

The batch screen (`screens/batch.rs`) hosts a queue of documents and applies
one implemented non-interactive operation to all of them. Inputs can be typed
or dropped onto the panel; a minimal shell hook routes drops there while the
screen is active instead of opening them as tabs. `BatchForm` builds the same
job specification the CLI parser does, the work runs on the shared
`JobManager` with cooperative cancel, and per-item statuses, overall progress,
a final summary, output paths, and a local report path are shown with bundle
strings and accessible names. The full guide, including naming, reports,
cancellation, and limitations, is [docs/batch.md](../../docs/batch.md).

## Reader workspace

The reader screen (`screens/reader.rs`) is the viewing workspace for the
`reader` domain (`crates/mpdfu-reader`): PDF pages through the engine, ePub
chapters as reflowed text, and CBZ/CBR comic pages. A session per workspace tab
keeps page, zoom mode, view rotation, layout, search results, links, and
thumbnail progress; the screen only renders and maps clicks to controller
calls. Thumbnails are generated in bounded batches with a bounded texture
cache, the page canvas draws search highlights and clickable link areas, and
external links become a shell action that hands the address to the OS
browser. Session restore is persisted through the GUI settings with a
reader-owned JSON schema. CBR (RAR 4/RAR 5) pages are read through a separate
bsdtar/libarchive helper (BSD-2-Clause) that streams one image to memory at a
time; nothing is extracted to disk. Missing helpers and protected
ePub/comic containers are reported clearly without any decryption attempt.
The full guide, including
printing, keyboard shortcuts, limitations, and the manual print checklist,
is [docs/reader.md](../../docs/reader.md).

## File dialogs

The shell uses a product-owned in-app file picker plus drag-and-drop, recent
files, and command-line arguments. A native dialog would mean adding `rfd` -
which on Linux pulls GTK3 (a native system dependency CI does not install) or
the XDG portal stack - or writing platform FFI by hand, which requires
`unsafe` and is forbidden in this workspace. The chosen fallback stays pure
Rust with no new system dependencies. The picker's listing/sorting/navigation
logic is a plain model tested against injected temporary directories.

## Background jobs

`model::jobs::JobManager` spawns long work on worker threads and streams
`JobEvent`s over a channel. The UI calls `poll()` once per frame; it drains
`try_recv` until empty and never blocks. Events carry their `JobId`, so events
for unknown or finished jobs are counted as stale and dropped instead of
corrupting state. Cancellation is cooperative: `request_cancel` flips an atomic
flag immediately (the UI shows "Cancelling…"), and the worker acknowledges by
sending `JobEvent::Cancelled`, timestamped so the one-second acknowledgement
budget is testable. Workers must check `JobContext::is_cancelled` at least every
few hundred milliseconds.

Tests cover progress appearing within one second, cancel acknowledgement
within one second, stale-event dropping, and that every poll stays far below
the 100 ms UI-blocking bound.

## Error presentation

`model::errors::ErrorReport` maps every runtime `MpdfuError` category to a
plain-language title, the failed operation, the affected file, the cause, a
next action, and a copyable technical section (category, exit code, full
message). Stack traces and bare engine codes are never shown. The dialog for
each category is exercised in tests.

## Strings and locale

Every user-visible shell string lives in `src/i18n/en.json`, addressed through
`TextId` constants (`t(TextId::...)` / `t_args(...)` for `{placeholder}`
substitution). A test fails if a declared id is missing from the bundle, if an
entry is empty, or if the bundle has an orphan key. `tools/check_gui_strings.py`
is a committed static lint that flags multi-word string literals in the UI
layer, so hardcoded strings are caught in review as well as by tests.

The UI language is English, but number, file-size, date, and time formatting
follow the OS locale (via `sys-locale`) and are unit-tested for `en-US`,
`de-DE`, and `fr-FR`.

## Accessibility baseline (WCAG 2.2 AA where applicable)

Automated:

- Text contrast is at least 4.5:1 against every surface and the focus outline
  at least 3:1 (unit tests in `theme.rs`); primary-button labels are tested
  against their fill.
- Status tones always pair a color with a glyph and a text label; nothing is
  color-only.
- The shell renders headlessly at 100%, 150%, and 200% display scaling, and the
  minimum window size fits a 1280x800 physical window at 200%.
- Every icon-only control carries a tooltip and an AccessKit label (for
  example the tab close button).
- Dialogs focus their default button, Escape always resolves to the safe
  action, and destructive confirmations default to Cancel.
- Modals are rendered every category in a headless egui pass.
- Every registered screen and workspace is rendered headlessly with AccessKit
  enabled by the shared harness in `src/a11y.rs`; tests assert names, roles,
  toggled/value states and Tab focus traversal, and a cross-screen test fails if
  any screen becomes nameless. Primary fields in the pages, conversion, forms,
  security and batch workspaces carry explicit bundle-provided names that
  preserve egui's role/value/placeholder (so password fields stay passwords).

The archived screen inventory, findings and PENDING manual gates are in
[`tools/verify/accessibility-audit-2026-12-18.md`](../../tools/verify/accessibility-audit-2026-12-18.md).

Manual keyboard walkthrough (run before releasing shell changes):

1. Tab/Shift+Tab reaches the menu bar, every navigation entry, tab strip and
   tab close buttons, and all content controls, in visual order.
2. Enter/Space activate the focused control; the focus outline is always
   visible.
3. Ctrl+O opens the picker (Esc closes it), Ctrl+K opens the palette (type to
   filter, Up/Down move, Enter runs, Esc closes), Ctrl+W closes the tab, Ctrl+Tab
   switches tabs, Alt+Home goes home, F1 lists shortcuts.
4. Closing a modified tab shows the confirmation with Cancel focused; Enter
   keeps the tab, Escape keeps the tab, only the explicit "Discard changes"
   button closes it.
5. Every dialog can be dismissed with Escape and never traps focus behind it.
6. Zoom the display to 100/150/200% and confirm no control is clipped.

Accessible name/role inspection: run the app with a platform accessibility API
enabled (AccessKit is on in eframe) and check with the AccessKit Inspector on
Windows/macOS or Accerciser on Linux that tabs expose their selected state,
buttons their names, progress bars their values, and dialogs their titles. A
screen reader (Narrator, NVDA, VoiceOver, Orca) should announce those names and
the tab close button as "Close tab <name>".

## Development

```sh
cargo test -p mpdfu-gui
cargo clippy -p mpdfu-gui --all-targets -- -D warnings
cargo run -q -p mpdfu-gui -- --smoke-exit   # headless, exits 0
python tools/check_gui_strings.py
```

The workspace pins Rust 1.88.0. Dependencies added by this crate
(`serde`/`serde_json`, `sys-locale`, `time`) are permissive,
Rust-1.88-compatible, and introduce no Linux system dependencies beyond what CI
already installs for eframe.
