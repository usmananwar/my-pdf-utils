# Accessibility conformance audit — issue #24

**Date:** 2026-12-18
**Scope:** every GUI surface in `crates/mpdfu-gui` (shell, tabs, dialogs,
palette, file picker, and all registered domain screens/workspaces).
**Target:** WCAG 2.2 AA where it applies to a desktop application.

This is an **internal audit**, not a certification or conformance claim. No
OS screen-reader walkthrough was performed on this host; those gates are
explicitly **PENDING manual QA**. The product makes no PDF/UA authoring or tag
remediation claim, and this pass did not change PDF tags.

## Method

1. Automated headless `egui::Context::run` with `enable_accesskit()`, capturing
   `platform_output.accesskit_update` trees and the focused node on each Tab
   press. The shared harness is `crates/mpdfu-gui/src/a11y.rs::test_support`.
2. Per-screen and per-workspace assertions of accessible **name**, **role**,
   checked/expanded **state**, text/numeric **value**, and Tab focus traversal.
3. Mutation guards: labels are compared to their `TextId` bundle keys, so a
   hardcoded or removed name fails a test.
4. Contrast, focus-outline, status-non-colour, scaling and minimum-window
   arithmetic are covered by `theme.rs` unit tests (run in the GUI crate).
5. Manual gates are recorded with their template and are not claimed as done.

## Screen / workspace inventory

All 25 registered screens are covered by the cross-screen floor test
`every_registered_screen_exposes_named_controls` (every screen exposes at least
one named interactive control and moves focus on Tab). The named screens below
additionally have per-workspace name/role/state/focus tests.

| Surface | Covered by | Names / roles / states checked | Result |
| --- | --- | --- | --- |
| Shell menu / home / tabs / navigation / status | `app::*` tests + cross-screen floor | menu and tab names, selected state, cancel button, focus | PASS (automated) |
| Command palette / file picker / dialogs | `app::palette`, `app::file_picker`, `app::dialogs` tests | names, Esc default/safe action, destructive confirm | PASS (automated) |
| Pages hub (Merge/Split/Extract/Rotate/Mix) | `pages_controls_expose_names_roles_states_and_focus` | 5 tool buttons, Run/Add/Remove/Move, 2 toggles, 4 named fields, focus | PASS |
| Create — image-to-PDF | `conversion_workspaces_expose_names_roles_states_and_focus` | tabs, Add/Remove/Move/Preview/Run, 3 toggles, image list name, focus | PASS |
| Create — scanner | same test, Scan case | tabs, List devices/Save/Run, toggles incl. Multi-page state, focus | PASS |
| Convert | same test, Convert case | tabs, Run, 3 toggles, named input/pages/format, focus | PASS |
| Compare / Insert / Compress / Redact / Edit / Annotate | existing `editing.rs` and `annotate.rs` AccessKit tests + cross-screen floor | names, roles, toggled states, conditional controls, focus | PASS (automated) |
| OCR | existing `ocr_controls_are_keyboard_reachable_and_named` | fields, DPI, Run, toggles, orientation, focus | PASS |
| Forms | `forms_controls_expose_names_roles_states_and_focus` | Export/Import/Reset/Flatten buttons, 5 toggles, named fields, focus | PASS |
| Protection | `security_workspaces_expose_names_roles_states_and_focus` | tabs, Inspect/Encrypt/Update/Decrypt, 7 permission states, confirm toggle, named fields | PASS |
| Sign | same test, Sign case | tabs, Import/List/Delete/Sign, toggles, focus | PASS |
| Verify | same test, Verify case | tabs, Verify/Clear actions, focus | PASS |
| Batch | `batch_controls_expose_names_roles_states_and_focus` | queue buttons, Run/Cancel, 3 toggles, named input/output/password, focus | PASS |
| Reader | `reader_toolbar_exposes_names_roles_and_focus` | prev/next, zoom, rotate, print, panel toggles, fit labels, focus | PASS |
| Placeholder fallback screens | cross-screen floor | named disabled button and focus | PASS |

## Findings and fixes

### Finding A — nameless form fields (fixed)

egui publishes a text field's **value** and **placeholder**, not a label. An
empty field therefore had no accessible name even when a visible label sat next
to it; combo boxes and spin buttons were likewise unnamed. This affected the
pages, conversion, forms, security and batch workspaces.

Fix: `a11y::name` writes only the AccessKit node label, preserving egui's role,
value and placeholder (so password fields keep `PasswordInput`). Applied to the
primary input, output, password, page-range, format-combo and queue fields in
those five workspaces, with per-field name/role assertions in the tests above.
Secondary fields in conditional panels still rely on their visible label plus
placeholder; they are included in the pending screen-reader walkthrough.

### Finding B — uneven automated coverage (fixed)

Before this pass only OCR, Annotate and Edit had AccessTree assertions. Every
screen/workspace now has a headless name/role/state/focus check, plus a
cross-screen floor that fails if any registered screen becomes nameless.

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
the screen audit.

## How to reproduce

```sh
cargo test -p mpdfu-gui                     # all per-screen + cross-screen a11y tests
python tools/verify/accessibility.py        # string lint, bundle structure, GUI tests, manual template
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
