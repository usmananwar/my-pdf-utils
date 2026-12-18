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
  controls carry tooltips and accessible labels; tabs expose their selected
  state; progress bars expose values.
- **Contrast**: text contrast is at least 4.5:1 and focus outlines at least
  3:1 against every surface, enforced by unit tests. Status tones always pair a
  colour with a glyph and text, never colour alone.
- **Scaling**: the shell is tested headlessly at 100%, 150% and 200% display
  scaling, and the minimum window size fits a 1280x800 screen at 200%.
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

## Getting help or reporting a barrier

Report accessibility barriers at
<https://github.com/usmananwar/my-pdf-utils/issues> and include: the screen or
dialog, the assistive technology and version, the OS, whether you used the
keyboard, screen reader or magnification, and what you expected to happen. If
the report contains personal documents, describe them instead of attaching
them.

See the [user guide](user-guide.md) for keyboard shortcuts and
[limitations.md](limitations.md) for the release-gate status.
