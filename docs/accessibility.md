# Accessibility

my-pdf-utils aims to meet WCAG 2.2 AA where it applies to a desktop application.
Accessibility is treated as a release gate, not an afterthought.

## What is implemented

- **Keyboard operation**: every shell action is reachable from the keyboard
  (menu bar, tab strip, navigation, dialogs, command palette). Shortcuts are
  listed in-app with `F1`.
- **Focus management**: dialogs focus their default button, `Escape` resolves
  to the safe action, destructive confirmations default to Cancel, and focus
  never escapes behind a modal.
- **Accessible names and roles**: the GUI runs with AccessKit enabled; icon-only
  controls carry tooltips and accessible labels; progress bars expose values.
  The programmatic naming pass covers text fields, combo boxes, spin buttons,
  sliders, checkboxes, list rows, dialog controls and the reader's rendered
  link hotspots, and password fields keep their `PasswordInput` role. Headless
  AccessKit tree/keyboard tests assert representative controls on the shell,
  palette, file picker, dialogs and every registered screen, plus a cross-screen
  floor (at least one named interactive control per screen). They are not an
  assertion of every individual widget
  (see the [audit report](../tools/verify/accessibility-audit-2026-12-18.md)).
- **Contrast**: text contrast is at least 4.5:1 and focus outlines at least
  3:1 against every surface, enforced by unit tests. Status tones always pair a
  colour with a glyph and text, never colour alone.
- **Scaling**: spacing arithmetic is tested at 100%, 125%, 150% and 200%
  display scaling, and the minimum window size fits a 1280x800 screen at 200%.
  A visual OS-scaling review is still a manual gate.
- **No colour-only meaning**, no flashing content, and no time-limited dialogs.

## Known gaps

- A keyboard walkthrough and a screen-reader audit with Narrator, NVDA,
  VoiceOver or Orca on real hardware have not been signed off. The manual
  template is [tools/verify/templates/manual-accessibility-audit.md](../tools/verify/templates/manual-accessibility-audit.md).
- The complex page canvases (edit, annotate, reader) are custom-drawn; their
  numeric keyboard alternatives exist, but a full screen-reader review is
  pending.
- The UI language is English only; locale formatting follows the OS.
- High-contrast OS themes are not separately tested; the app has its own light
  and dark themes with tested contrast.

## Scope of the claim

This is an internal audit, not a certification or a declaration of full WCAG
2.2 AA conformance. The automated checks cover names, roles, `Toggled` states,
text/numeric values, focus traversal, contrast arithmetic and scaling
arithmetic; they do not replace a human keyboard or screen-reader walkthrough.
egui 0.32 does not publish an `Expanded` AccessKit property or a selected state
on selectable labels, so no such assertion is claimed; selection is verified
functionally by the status text that follows the active view. The archived
audit and its PENDING manual gates are in
[`tools/verify/accessibility-audit-2026-12-18.md`](../tools/verify/accessibility-audit-2026-12-18.md).

PDF/UA authoring and tag remediation are out of scope. Non-structural
operations preserve existing PDF tags, but the product makes no PDF/UA claim.

## Getting help or reporting a barrier

Report accessibility barriers at
<https://github.com/usmananwar/my-pdf-utils/issues> and include: the screen or
dialog, the assistive technology and version, the OS, whether you used the
keyboard, screen reader or magnification, and what you expected to happen. If
the report contains personal documents, describe them instead of attaching
them.

See the [user guide](user-guide.md) for keyboard shortcuts and
[limitations.md](limitations.md) for the release-gate status.
