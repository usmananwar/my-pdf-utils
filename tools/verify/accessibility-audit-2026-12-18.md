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
   checked/expanded **state**, text/numeric **value**, and Tab focus traversal.
   Value and `Toggled` assertions are real; note that egui 0.32 does not publish
   an `Expanded` property on AccessKit nodes, so no expanded-state assertion is
   claimed (the state is not available to assert).
3. Mutation guards: labels are compared to their `TextId` bundle keys, so a
   hardcoded or removed name fails a test. The cross-screen floor now filters
   out static labels and requires a **named interactive** control per screen
   with a non-empty `active_document` state.
4. Contrast, focus-outline, status-non-colour, scaling and minimum-window
   arithmetic are covered by `theme.rs` unit tests (run in the GUI crate).
5. Manual gates are recorded with their template and are not claimed as done.

## Coverage evidence

| Surface | Covered by | Names / roles / states checked | Result |
| --- | --- | --- | --- |
| Shell menu / home / navigation / status / tabs | `app::a11y_tests::*` (real AccessKit trees) | menu and tab names, roles, selected/focused controls, tab close name | PASS (automated) |
| Command palette | `app::a11y_tests::command_palette_…` | query field name/role/value (`"page"`), command labels, focus | PASS (automated) |
| File picker | `app::a11y_tests::file_picker_…` | path field name/role, Up/Open/Cancel buttons, focus | PASS (automated) |
| Modal dialogs | `app::a11y_tests::modal_dialogs_…` | destructive and safe button names, default focus on Cancel | PASS (automated) |
| Pages hub (Merge/Split/Extract/Rotate/Mix) | `pages_controls_expose_names_roles_states_and_focus` | 5 tool buttons, Run/Add/Remove/Move, toggles, row-unique field names, values, focus | PASS |
| Create — image-to-PDF / scanner / convert | `conversion_workspaces_expose_names_roles_states_and_focus` | tabs, buttons, toggles, every named field/combo/spin, focus | PASS |
| Compare / Insert / Compress / Redact | `editing_workspaces_expose_named_controls_and_values` | path/password fields with values, combo roles, checkbox `Toggled` state, focus | PASS (automated) |
| Edit / Annotate | existing `editing.rs` and `annotate.rs` AccessKit tests | canvas, object list, text fields, spins, handles, values, focus | PASS |
| OCR | `ocr_controls_are_keyboard_reachable_and_named` | fields, DPI, Run, toggles, orientation, focus | PASS |
| Forms | `forms_controls_expose_names_roles_states_and_focus` | buttons, toggles, field editor, combos/spins, focus | PASS |
| Protection / Sign / Verify | `security_workspaces_expose_names_roles_states_and_focus` | tabs, actions, 7 permission states, all signing fields, focus | PASS |
| Batch | `batch_controls_expose_names_roles_states_and_focus` | queue buttons, Run/Cancel, toggles, row-unique input/argument fields, focus | PASS |
| Reader | `reader_toolbar_exposes_names_roles_and_focus` | toolbar, search/print/password fields, combos, focus | PASS |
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
suite plus the cross-screen floor, which fails if a name is removed from any
registered screen.

## Findings and fixes

### Finding A — nameless form fields (fixed)

Primary and secondary fields across pages, conversion, forms, security,
signing, batch, reader, editing and annotate now carry names from the English
bundle. Every field is covered by a per-workspace AccessKit assertion; values
are asserted for representative named fields.

### Finding B — uneven automated coverage (fixed)

Earlier coverage claimed shell/palette/file-picker/dialog names and
Compare/Insert/Compress/Redact coverage without AccessKit tests. Real headless
AccessKit tests now exist for all of those surfaces (see the table), plus a
cross-screen floor that fails if any registered screen loses its named
interactive controls.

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

- [x] Automated name/role/state/focus checks across every screen/workspace
- [x] Mutation guards prove critical labels come from the bundle
- [x] Contrast/focus/status/scaling arithmetic checked
- [ ] Keyboard-only walkthrough on real hardware — **PENDING manual QA**
- [ ] Screen-reader pass (Narrator / NVDA / VoiceOver / Orca) — **PENDING manual QA**
- [ ] High-contrast OS theme and 100/150/200% visual review — **PENDING manual QA**

There are zero open **critical/serious findings from automated checks**. The
manual gates above are not signed off, so this audit does not assert full WCAG
2.2 AA conformance and must not be presented as a certification.
