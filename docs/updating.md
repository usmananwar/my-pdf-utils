# Updating and uninstalling

There is no auto-updater and no update check. Updates are manual and offline:
download a newer package from the project releases page when you have network
access, verify its checksum, then install it.

## Before updating

1. Read the release notes and [limitations.md](limitations.md).
2. Close the GUI and any running `mpdfu`/printer jobs.
3. Verify the download against `SHA256SUMS` from the release:

```sh
sha256sum -c SHA256SUMS --ignore-missing
# Windows:
Get-FileHash .\my-pdf-utils-<version>-windows-x64-setup.exe -Algorithm SHA256
```

Your per-user configuration (recent files, presets, OCR language packs, key
store, reader sessions) lives outside the program directory and normally
survives an upgrade. The signing key store is wherever you chose to keep it.

## Windows

Run the new setup over the existing installation (same or newer version).
Inno Setup replaces the installed files and keeps settings. To remove:
Settings -> Apps -> my-pdf-utils -> Uninstall, or
`"C:\Program Files\my-pdf-utils\unins000.exe"`. Uninstall removes the program
files, Start Menu entries and the OCR `PATH` entry; documents and per-user
settings remain. Delete `%APPDATA%\my-pdf-utils` and
`%LOCALAPPDATA%\my-pdf-utils` yourself to reset settings/logs.

## macOS

Drag the new `my-pdf-utils.app` into Applications and choose Replace. To
remove, quit the app, drag it to the Trash, and remove the optional
`/usr/local/bin/mpdfu` symlink. Configuration under `~/.config/my-pdf-utils`
can be deleted manually.

## Linux

```sh
# deb
sudo apt install ./my-pdf-utils_<version>_amd64.deb
sudo apt remove my-pdf-utils
# rpm
sudo dnf upgrade ./my-pdf-utils-<version>-1.x86_64.rpm
sudo dnf remove my-pdf-utils
# AppImage: replace the file; nothing is installed
```

Configuration under `~/.config/my-pdf-utils` is kept on removal.

## Language packs and printer assets

- OCR language packs installed under the config directory stay across upgrades;
  reinstall them if you reset the config.
- The virtual printer is a separate admin install. Upgrading the application
  does not silently reinstall it; re-run its install script if the helper path
  changed. Uninstall it first with the matching script if you remove the app
  (see [printing-scanning.md](printing-scanning.md)).
