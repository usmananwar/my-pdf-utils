# Printing and scanning

Two optional OS integrations sit beside the app: a **virtual PDF printer** and
**scanner capture**. Both use local OS components and the bundled helpers,
never the network. The authoritative, detailed guides are
[tools/print/README.md](../tools/print/README.md) (printer) and
[tools/create/README.md](../tools/create/README.md) (scanner).

## Virtual PDF printer

The printer queue sends finished jobs to the headless `mpdfu-printer` helper,
which renders them through the engine and writes collision-safe PDFs to your
output folder (`~/Documents/my-pdf-utils/printed` by default,
`MPDFU_PRINT_OUTPUT_DIR` overrides). PDF and plain-text jobs are supported;
PostScript and EMF/XPS streams are rejected cleanly with no partial output.

### Windows (admin)

```powershell
# Preview (no elevation needed)
powershell -ExecutionPolicy Bypass -File "$env:ProgramFiles\my-pdf-utils\print\windows\install.ps1" -DryRun

# Install / verify / uninstall (elevated for install and uninstall)
powershell -ExecutionPolicy Bypass -File "$env:ProgramFiles\my-pdf-utils\print\windows\install.ps1"
powershell -ExecutionPolicy Bypass -File "$env:ProgramFiles\my-pdf-utils\print\windows\verify.ps1"
powershell -ExecutionPolicy Bypass -File "$env:ProgramFiles\my-pdf-utils\print\windows\uninstall.ps1"
```

The install uses inbox Windows drivers only (no signed custom driver), creates a
local file port and a per-user logon watcher task. Output PDFs are kept on
uninstall. Print one job, let the watcher consume it, then print the next: the
spool port is a single fixed file.

### macOS and Linux (CUPS, admin)

```sh
# Preview / install / verify / uninstall
sh /usr/share/my-pdf-utils/print/cups/install.sh --dry-run   # or Resources/print/cups in the app
sudo sh /usr/share/my-pdf-utils/print/cups/install.sh
sh /usr/share/my-pdf-utils/print/cups/verify.sh
sudo sh /usr/share/my-pdf-utils/print/cups/uninstall.sh
```

On macOS the scripts live in
`/Applications/my-pdf-utils.app/Contents/Resources/print/cups/`. Install adds a
CUPS backend, PPD and queue; uninstall removes exactly the product-owned files
and keeps output PDFs. CUPS backends run with restricted privileges, so the
output folder must be writable by the CUPS user (`lp` on Linux); the installer
sets an ACL where possible and the detailed guide explains fixes.

### Common printer issues

| Symptom | Cause / fix |
| --- | --- |
| Install asks for elevation | Expected: queues are system state. Run elevated/with `sudo`, or use the dry-run. |
| Queue exists but jobs do not produce PDFs | Windows: watcher task not running. CUPS: run `verify.sh`, check queue errors and output-folder permissions. |
| PostScript rejected (exit 5) | No PostScript interpreter is bundled. Print to PDF from the app instead. |
| Unsupported/binary spool stream | The driver produced EMF/XPS. Use a PDF-producing queue. |
| Output looks rasterised | Expected when paper/orientation/scale/colour change; matching options preserve vectors. |
| Second Windows queue refused | Inbox-driver limitation; remove a conflicting queue or use the existing one. |

The full matrix of manual print checks on real hardware is a release gate in
the printer guide.

## Scanner capture

`mpdfu scan` and the GUI Scan panel use a local backend per platform:

| Platform | Backend | Requirements |
| --- | --- | --- |
| Linux | `sane` | SANE installed and the device visible to the user |
| Windows | `wia` | WIA service and a WIA/TWAIN-compatible driver |
| macOS | `imagecapture` | Image Capture-compatible scanner |

```sh
mpdfu scan --list-backends
mpdfu scan --backend sane --list-devices
mpdfu scan --device <ID> --dpi 300 --duplex long-edge --multi-page --ocr --ocr-lang eng
```

If no device is listed: check the cable/network, install the vendor driver, and
on Linux confirm the user is in the `scanner`/`lp` group and `scanimage -L`
works. Scanner hardware is validated manually (no device in CI); see
[create.md](create.md) for settings, multi-page collection and OCR-assisted
scanning.
