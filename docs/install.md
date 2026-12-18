# Install, uninstall and upgrade

my-pdf-utils ships fully offline packages for Windows, macOS and Linux. No
installer step downloads anything, and the product has no auto-updater. Every
package bundles the OCR helper and English data, the offline documentation,
license texts, third-party notices and an SBOM.

Artifact names follow `my-pdf-utils-<version>-<platform>-<arch>.<ext>`. See
[release.md](release.md) for the versioning scheme and [updating.md](updating.md)
for upgrades.

## What every package contains

| Content | Location (typical) |
| --- | --- |
| GUI `my-pdf-utils` and CLI `mpdfu` | program directory (Windows), app bundle (macOS), `/usr/bin` + `/usr/lib/my-pdf-utils` (Linux) |
| Printer helper `mpdfu-printer` | next to the other binaries |
| OCR helper and `eng`/`osd` data | `ocr/` (Windows), `Resources/ocr/` (macOS), `/usr/lib/my-pdf-utils/ocr/` (Linux) |
| CBR helper | system `tar`/bsdtar on Windows/macOS; bundled bsdtar on Linux (`/usr/lib/my-pdf-utils/bin/bsdtar`) |
| Offline docs (this folder) | `docs/` next to the app, `Resources/docs/`, or `/usr/share/doc/my-pdf-utils/docs/` |
| Licenses, notices, SBOM | `licenses/` and `sbom/` next to the docs |
| Virtual-printer assets | `print/` (Windows), `Resources/print/cups` (macOS), `/usr/share/my-pdf-utils/print/cups` (Linux) |

Additional OCR languages are not bundled. Install local packs with
`mpdfu langpack install --dir <DIR> --lang <CODE>`; they are stored per user and
survive upgrades (see [ocr.md](ocr.md)).

## Windows (x64)

Artifacts: `...-windows-x64-setup.exe` (Inno Setup installer) and
`...-windows-x64-portable.zip`.

```powershell
# Interactive install
my-pdf-utils-0.1.0-windows-x64-setup.exe

# Silent install / uninstall (administration)
my-pdf-utils-0.1.0-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
& "$env:ProgramFiles\my-pdf-utils\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
```

- Installs per machine to `C:\Program Files\my-pdf-utils` (admin required).
- Adds `...\my-pdf-utils\ocr` to the machine `PATH` so `mpdfu` and the OCR
  helper are found from new terminals and from the GUI. Open a new terminal (or
  sign out/in) after installing.
- Creates Start Menu entries and optionally a desktop shortcut. Uninstall
  removes files, shortcuts and the `PATH` entry; your documents and per-user
  settings are kept.
- Uninstall from Settings -> Apps -> my-pdf-utils, or run `unins000.exe`.
- SmartScreen will warn because the build is unsigned: "More info" -> "Run
  anyway". See [limitations.md](limitations.md).

Portable ZIP: extract anywhere and run `bin\my-pdf-utils.exe` or
`bin\mpdfu.exe`. For OCR, add the extracted `ocr` folder to `PATH` or set
`MPDFU_TESSERACT` and `TESSDATA_PREFIX` for the session.

The virtual printer is an optional, separate admin step:
[printing-scanning.md](printing-scanning.md).

## macOS (universal app)

Artifact: `...-macos-universal.dmg`.

1. Open the DMG and drag `my-pdf-utils.app` into `Applications`.
2. First launch: the build is unsigned and not notarized, so macOS blocks a
   normal double-click. Right-click the app -> **Open** -> **Open**, or allow it
   under System Settings -> Privacy & Security -> "Open Anyway".
3. Optional CLI on `PATH`:

```sh
sudo ln -sf /Applications/my-pdf-utils.app/Contents/MacOS/mpdfu /usr/local/bin/mpdfu
mpdfu --version
```

Uninstall: quit the app, drag `my-pdf-utils.app` from Applications to the
Trash, and remove the CLI symlink if you created it. Per-user settings under
`~/.config/my-pdf-utils` (see [privacy.md](privacy.md)) are kept unless you
delete them.

The CUPS virtual printer is an optional admin step:
[printing-scanning.md](printing-scanning.md).

## Linux (x86_64)

Artifacts: `...-linux-x86_64.AppImage`, `..._amd64.deb`,
`...-1.x86_64.rpm`.

```sh
# AppImage (no installation)
chmod +x my-pdf-utils-0.1.0-linux-x86_64.AppImage
./my-pdf-utils-0.1.0-linux-x86_64.AppImage            # GUI
./my-pdf-utils-0.1.0-linux-x86_64.AppImage --cli --help  # CLI
# Without FUSE:
./my-pdf-utils-0.1.0-linux-x86_64.AppImage --appimage-extract-and-run --cli --version

# Debian/Ubuntu
sudo apt install ./my-pdf-utils_0.1.0_amd64.deb
# or: sudo dpkg -i my-pdf-utils_0.1.0_amd64.deb && sudo apt-get -f install

# Fedora/RHEL/openSUSE
sudo dnf install ./my-pdf-utils-0.1.0-1.x86_64.rpm
# or: sudo rpm -i my-pdf-utils-0.1.0-1.x86_64.rpm
```

Uninstall:

```sh
sudo apt remove my-pdf-utils     # deb
sudo dnf remove my-pdf-utils     # rpm
# AppImage: delete the file; per-user settings stay in the config directory.
```

- `mpdfu` and `my-pdf-utils` are installed under `/usr/bin`; the real binaries,
  OCR helper/data and private libraries live under `/usr/lib/my-pdf-utils`.
- A desktop entry is installed under `/usr/share/applications`.
- The package is not signed by a distribution repository. If your package
  manager complains about an untrusted origin, install it explicitly as shown
  above or verify the SHA-256 from the release notes first.
- The build targets x86_64 with the glibc of the current Ubuntu LTS runner.
  Older distributions may need a source build (see [platforms.md](platforms.md)).

The CUPS virtual printer is an optional admin step:
[printing-scanning.md](printing-scanning.md).

## Offline installation

Nothing in the installers or in the product connects to the network:

- all binaries, the OCR helper, `eng`/`osd` data, docs, licenses and the SBOM
  are inside the package;
- there is no license check, account, telemetry, update check or first-run
  download;
- optional printer setup uses OS components only (Windows print subsystem or
  CUPS) and local scripts.

You can therefore install on a network-isolated machine by copying the
package over removable media. Verify its SHA-256 against `SHA256SUMS` from the
release first.

## Troubleshooting installation

| Symptom | Fix |
| --- | --- |
| Windows SmartScreen blocks the setup | Unsigned build: "More info" -> "Run anyway". Verify the checksum first. |
| `mpdfu` not found after Windows install | The `PATH` entry applies to new processes; open a new terminal or sign out/in. |
| macOS says the app is damaged or from an unidentified developer | Unsigned: right-click -> Open, or System Settings -> Privacy & Security. Re-download if the DMG checksum does not match. |
| AppImage will not start (FUSE) | Use `--appimage-extract-and-run`, or install `libfuse2` on distributions that still package it. |
| GUI fails to open on Linux | The GUI needs an OpenGL-capable desktop session (X11 or Wayland). The CLI works headless. |
| OCR reports no helper | Packaged builds set it automatically; portable use needs `MPDFU_TESSERACT` and `TESSDATA_PREFIX` (see [ocr.md](ocr.md)). |
| OCR reports missing language | Only English is bundled; install packs with `mpdfu langpack install` (see [ocr.md](ocr.md)). |
| Printer setup needs elevation | Expected: queue installation is an administrator step. The guide explains the exact commands. |
