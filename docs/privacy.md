# Privacy and offline statement

my-pdf-utils is offline and local-first by design.

## What the product does not do

- No accounts, registration, license server or sign-in.
- No telemetry, analytics, crash reporting or usage tracking.
- No automatic update checks and no auto-updater. Updates are manual
  ([updating.md](updating.md)).
- No network calls from the product, the installer or the uninstaller. The
  installers contain everything they need; nothing is downloaded at install or
  run time.
- No cloud OCR or cloud conversion. OCR runs a bundled local helper executable.
- No background services beyond the optional local print helper/watcher that
  you install yourself for the virtual printer.

The only network-adjacent behaviour is user-initiated: clicking an `http(s)`
link in a document hands the address to your operating system's browser. The
product itself does not open a connection.

## What is stored locally

| Data | Location |
| --- | --- |
| Recent files, GUI settings, reader session | per-user config directory |
| Insert presets and recent settings | `<config>/presets` |
| OCR language packs | `<config>/tessdata` |
| Signing key store (encrypted with your passphrase) | directory you choose |
| Logs | per-user log directory |
| Batch reports, outputs | paths you choose |

Default config directory: `%APPDATA%\my-pdf-utils` on Windows and
`~/.config/my-pdf-utils` on macOS/Linux. Logs default to
`%LOCALAPPDATA%\my-pdf-utils\logs` (Windows) or
`~/.local/state/my-pdf-utils/logs` (macOS/Linux). Override with
`MPDFU_CONFIG_DIR` (and `MPDFU_LOG_DIR`/`MPDFU_TEMP_DIR` for logs and
temporary workspace). Deleting the config directory resets settings and
removes installed language packs and presets. Documents are only written where
you ask.

## Passwords and secrets

Document passwords come from `--password`, `MPDFU_PASSWORD`,
`--password-stdin`, or an interactive prompt. They are held in redacted,
zeroizing memory, never logged and never written to JSON output. The signing key
store is protected by your passphrase.

## Updates

There is no update channel in the product. You update by installing a newer
package over the old one from the releases page; see [updating.md](updating.md).

## Network verification

`tools/verify/offline_audit.py` statically audits source and direct
dependencies for network/update APIs, with an injection self-test, and can run
the test suite inside a network namespace on Linux. Release workflows verify
that installers and scripts contain no downloader or updater commands. See
[verification.md](verification.md).

## Reporting a privacy concern

Open a public issue (without secrets or personal documents) or use the private
reporting path in [SECURITY.md](../SECURITY.md).
