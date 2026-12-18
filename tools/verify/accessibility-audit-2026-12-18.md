# Accessibility conformance audit — issue #24

**Date:** 2026-12-18 (revised after independent verification)
**Scope:** every GUI surface in `crates/mpdfu-gui` (shell, tabs, dialogs,
palette, file picker, and all registered domain screens/workspaces).
**Target:** WCAG 2.2 AA where it applies to a desktop application.

This is an **internal audit**, not a certification or conformance claim.
No OS screen-reader walkthrough was performed on this host; those gates are
explicitly **PENDING manual QA**. The product makes no PDF/UA authoring or tag
remediation claim, and this pass did not change PDF tags.

## Inventory (corrected)

The GUI registers **8 screens**, one per domain, as reported by `--smoke-exit`
and `DOMAINS`: `pages`, `editing`, `conversion`, `ocr`, `forms`, `security`,
`batch`, `reader`. The approximately **25** user-facing states are
workspaces/tabs/modes *inside* those screens (5 page tools, 6 editing modes,
3 create tabs, 3 security workspaces, plus the OCR/forms/batch/reader panels
and shell overlays), not 25 separately registered screens. Earlier wording
that said "25 registered screens" was wrong and has been corrected here.

## Method

1. Automated headless `egui::Context::run` with `enable_accesskit()`, capturing
   `platform_output.accesskit_update` trees and the focused node on each Tab
   press. Shared harnesses: `a11y::test_support::render_frames` (single `Ui`)
   and `render_context_frames` (whole-shell `ctx` closure).
2. Per-screen and per-workspace assertions of accessible **name**, **role**,
   `Toggled` **state**, text/numeric **value**, and Tab focus traversal. These
   assert a **representative subset** per workspace (primary controls, key
   fields and toggles), not every widget. Value and `Toggled` assertions are
   real; egui 0.32 publishes neither an `Expanded` property nor a selected
   state on selectable labels, so no such assertion is claimed. Selection is
   checked functionally by the status text that follows the active view.
3. Mutation guards: asserted names come from `TextId` bundle keys, so a
   divergence between an asserted label and the bundle fails a test. The
   cross-screen floor filters out static labels and requires **at least one
   named interactive control per registered screen** (with a non-empty
   `active_document` state) plus named primary actions on key screens. It is a
   floor, NOT a guarantee that removing an arbitrary name fails a test.
4. Contrast, focus-outline, status-non-colour, scaling and minimum-window
   arithmetic are covered by `theme.rs` unit tests (run in the GUI crate).
5. Manual gates are recorded with their template and are not claimed as done.

## Coverage evidence

| Surface | Covered by | Names / roles / states checked | Result |
| --- | --- | --- | --- |
| Shell menu / home / navigation / status / tabs | `app::a11y_tests::*` (real AccessKit trees) | menu/navigation/tab-close names and roles, status **text** exposure, focus; selection is checked functionally by status text (egui exposes no selected property) | PASS (automated) |
| Command palette | `app::a11y_tests::command_palette_…` | query field name/role/value (`"page"`), command labels, focus | PASS (automated) |
| File picker | `app::a11y_tests::file_picker_…` | path field name/role, Up/Open/Cancel buttons, focus | PASS (automated) |
| Modal dialogs | `app::a11y_tests::modal_dialogs_…` | destructive and safe button names, **default** focused node is Cancel (no Tab), plus Tab reachability | PASS (automated) |
| Pages hub (Merge/Split/Extract/Rotate/Mix) | `pages_controls_expose_names_roles_states_and_focus` | 5 tool buttons, Run/Add/Remove/Move, toggles, row-unique field names, values, focus; label-in-name check on the path field | PASS |
| Create — image-to-PDF / scanner / convert | `conversion_workspaces_expose_names_roles_states_and_focus` | tabs, buttons, toggles, **representative** named fields/combo/spin, focus | PASS |
| Compare / Insert / Compress / Redact | `editing_workspaces_expose_named_controls_and_values` | representative path/password fields with values, combo roles, checkbox `Toggled` state, focus | PASS (automated) |
| Edit / Annotate | existing `editing.rs` and `annotate.rs` AccessKit tests | canvas, object list, representative text fields, spins, handles, values, focus | PASS |
| OCR | `ocr_controls_are_keyboard_reachable_and_named` | representative fields, DPI, Run, toggles, orientation, focus | PASS |
| Forms | `forms_controls_expose_names_roles_states_and_focus` | representative buttons, toggles, field editor, combos/spins, focus | PASS |
| Protection / Sign / Verify | `security_workspaces_expose_names_roles_states_and_focus` | tabs, actions, 7 permission states; representative protection, signing and verify field names/roles, focus (not every signing field) | PASS |
| Batch | `batch_controls_expose_names_roles_states_and_focus` | queue buttons, Run/Cancel, toggles, representative row-unique input/argument fields and the new-input field, focus | PASS |
| Reader | `reader_toolbar_exposes_names_roles_and_focus`, `reader_links_are_named_and_keyboard_operable` | toolbar, search/print/password fields, combos, focus; **rendered link hotspots** named with `Link` role and description, and a keyboard-reachable link button | PASS |
| Placeholder fallback screens | cross-screen floor | named disabled button and focus | PASS |

## Naming remediation

egui publishes a text field's **value** and **placeholder**, not a label, so an
empty field was nameless even with a visible label next to it. The fix attaches
a programmatic name through `a11y::name_text` / `name_combo` / `name_spin` or
`WidgetInfo::labeled` while preserving the egui role, value and placeholder
(password fields keep `PasswordInput`).

Systematic audit of the production GUI source (excluding test modules) found
**143 TextEdit construction sites, 47 DragValue, 4 Slider and 27 ComboBox**
sites. Before this pass roughly twenty had explicit names. After this pass:

- **176** explicit `a11y::name*` calls and **44** `WidgetInfo::labeled` calls;
- a source-level audit of every widget construction site found **0 remaining
  sites without a nearby naming call** (long combo bodies were checked
  manually);
- repeated rows are now unique: `Input path 1`, `Input path 2`,
  `Pages for input 1`, `Batch Input 1`, `Argument 1`, and so on;
- password fields keep their value hidden and their `PasswordInput` role.

The audit script is a local helper; the durable evidence is the automated test
suite plus the cross-screen floor. The floor requires at least one named
interactive control per registered screen and named primary actions on key
screens; it is not a claim that removing an arbitrary name fails a test.

## Findings and fixes

### Finding A — nameless form fields (fixed)

Primary and secondary fields across pages, conversion, forms, security,
signing, batch, reader, editing and annotate now carry names from the English
bundle. Per-workspace AccessKit assertions cover a **representative subset**
(primary controls, key fields and toggles); most individual signing/verify
fields and many repeated rows are named in production but are not individually
asserted. Values are asserted for representative named fields.

### Finding B — uneven automated coverage (fixed)

Earlier coverage claimed shell/palette/file-picker/dialog names and
Compare/Insert/Compress/Redact coverage without AccessKit tests. Real headless
AccessKit tests now exist for all of those surfaces (see the table), plus a
cross-screen floor requiring a named interactive control on every registered
screen. The floor is a minimum, not a per-widget guarantee.

### Finding D — unnamed reader link overlay (fixed)

The rendered link hotspots were `ui.interact` regions with no visible widget,
hence no accessible name, role or description and no obvious keyboard target.
They now publish a bundle-derived name (`Link: {title}`), the `Link` role and a
description pointing to the keyboard-operable Links panel, and a dedicated test
asserts the hotspots are named and that a link button is reachable by Tab. A
source scan found no other unnamed interactive regions: the edit/annotate
canvases and their resize handles already use `WidgetInfo::labeled`.

### Finding E — label-in-name alignment (fixed)

Two accessible names did not contain their visible hint text (WCAG 2.5.3
speech-input risk): the pages path-row name was "Input path N" against a
visible "File path" hint, and the batch new-input name was "Add empty row"
against a visible hint that also showed a literal `{index}` placeholder. The
pages row name is now "File path {number}" (visible text plus a unique row
number), and the batch field's visible hint and accessible name are both
"New input path". Regression assertions check containment and uniqueness.

### Finding C — keyboard/AT walkthrough (open, manual)

No physical keyboard or OS screen reader was available on the audit host. The
keyboard-only walkthrough, screen-reader announcement review, high-contrast and
100/150/200% visual scaling checks remain **PENDING**. Template:
`tools/verify/templates/manual-accessibility-audit.md`.

## Contrast, focus, status and scaling (automated)

`theme.rs` tests assert, for both light and dark palettes: body/muted text
≥ 4.5:1 on every surface; focus outline ≥ 3:1; accent and status roles ≥ 3:1;
primary-button label ≥ 4.5:1 on its fill; status tones always carry a glyph and
text; spacing scales monotonically for 1.0/1.25/1.5/2.0; the minimum window
fits a 1280×800 physical window at 200%. No colour-only status was found in
the screen audit. Scaling checks are arithmetic/headless, not a visual OS
review.

## How to reproduce

```sh
cargo test -p mpdfu-gui                     # all per-screen + cross-screen a11y tests
python tools/verify/accessibility.py        # string lint, bundle, GUI tests, manual template
python tools/check_gui_strings.py
```

## Sign-off

- [x] Automated name/role/`Toggled`-state/value/focus checks on representative
      controls of every screen/workspace, plus a cross-screen floor
- [x] Mutation guards prove asserted labels come from the bundle
- [x] Default focused node in the destructive dialog is asserted to be Cancel
- [x] Contrast/focus/status/scaling arithmetic checked
- [x] Rendered reader link hotspots named and keyboard-operable; label-in-name
      alignment checked on the two previously mismatched fields
- [ ] Keyboard-only walkthrough on real hardware — **PENDING manual QA**
- [ ] Screen-reader pass (Narrator / NVDA / VoiceOver / Orca) — **PENDING manual QA**
- [ ] High-contrast OS theme and 100/150/200% visual review — **PENDING manual QA**

There are zero open **critical/serious findings from automated checks**. The
manual gates above are not signed off, so this audit does not assert full WCAG
2.2 AA conformance and must not be presented as a certification.
