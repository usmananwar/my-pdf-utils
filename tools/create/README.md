# Create helper scripts and manual hardware checklist

This directory holds the local scanner helpers embedded by
`crates/mpdfu-conversion` and staged into a private temporary directory at run
time. They are shipped unmodified, invoked by explicit argv, and use no
network. See [`docs/create.md`](../../docs/create.md) for the full CLI/GUI
behaviour.

## Backend helpers

- `backends/wia_capture.ps1` — Windows Image Acquisition helper. Modes:
  `list`, `capabilities`, `acquire`. Output is a line protocol
  (`DEVICE|<id>|<name>`, `CAP|...`, `PAGE|<path>`). Arguments arrive as typed
  PowerShell parameters; no untrusted text is interpolated into a command
  string. WIA 2.0 feeder/flatbed items are selected by their reported category,
  settings are applied to the selected item, and bounded repeated transfers
  stop at the page limit or the feeder-empty signal.
- `backends/imagecapture.swift` — macOS Image Capture (ImageCaptureCore)
  helper with `list` and `acquire` modes and the same line protocol. It needs
  local Swift command-line tools and a real device; where those are absent the
  Rust adapter reports a clear unavailable diagnostic (it never fabricates a
  scan). The helper is type-checked in macOS CI; the runner has no attached
  scanner, so physical capture remains a manual release gate.

SANE on Linux needs no bundled script: the adapter invokes a locally installed
`scanimage` directly.

## Manual hardware matrix (release gate, not run in CI)

The adapter contract is exercised on Windows, macOS and Linux by a deterministic
mock backend: device discovery, capabilities, defaults, duplex, multi-page
collection, timeouts, faults, cancellation, absent-driver diagnostics and
settings persistence are all asserted automatically. Those tests prove the
adapter interface and error handling, **not** that a physical device scans.

Before a release that claims scanner support, validate at least one real device
per platform by hand and record the result:

| Platform | Example device class | Checks |
| --- | --- | --- |
| Linux | Document feeder with SANE `scanimage` | `mpdfu scan --backend sane --list-devices`; single and duplex multi-page capture; 300 dpi colour; output page count and geometry |
| Windows | WIA feeder/scanner | `mpdfu scan --backend wia --list-devices`; duplex long-edge; single vs multi-page; persisted settings after restart |
| macOS | Image Capture capable scanner | `mpdfu scan --backend imagecapture --list-devices`; 300 dpi; multi-page; explicit absent-helper message when Swift tools are missing |

For each row, confirm: no input file is modified; a timeout kills the helper;
an absent device produces an actionable message and no PDF; and an OCR-enabled
scan yields a searchable PDF with at least one expected word. Record the device
model, driver/helper version, and the observed results in the release notes.

## Helper smoke checks

When a local helper is installed, smoke-test the run path in a temporary
directory:

```
mpdfu scan --list-backends --json
mpdfu scan --backend sane --list-devices --json
mpdfu scan --device <ID> --dpi 300 --duplex single --json
```

No output file should be written by the listing commands. The same commands
with `--dry-run` plan a name without touching hardware.
