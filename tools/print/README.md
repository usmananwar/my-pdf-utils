# Virtual PDF printer

Installable, cleanly uninstallable virtual printer for Windows, macOS,
and Linux. Every platform routes finished print jobs to the same
headless helper, `mpdfu-printer`
(`crates/mpdfu-conversion/src/bin/mpdfu-printer.rs`, shared job logic in
`crates/mpdfu-conversion/src/printer.rs`), which renders each page
through the shared `mpdfu-engine` and writes PDF output atomically.
Everything here is offline: the printer path performs zero network
operations, never downloads anything, and shell commands are never
built from job data (titles and options are parsed as data only).

This document is the offline install/uninstall/troubleshooting guide.
Packaging (#22) consumes these scripts and assets.

## How a job reaches a PDF

```text
application print dialog
  -> OS spooler (Windows print subsystem / CUPS)
  -> platform routing (below)
  -> mpdfu-printer helper (engine rendering, option handling)
  -> <output dir>/<sanitized title>.pdf   (atomic, collision-safe)
```

### Supported incoming job formats

| Format | Handling |
| --- | --- |
| PDF | Primary format on all platforms. Pages are preserved as vectors when the requested paper/orientation/scale/colour already match; otherwise each page is rasterised through the engine and re-imaged onto the requested sheet (see "When pages are rasterised"). |
| Plain text (UTF-8) | Rendered with a core font onto the requested paper, wrapped and paginated. |
| PostScript | Recognised and cleanly rejected (exit 5) with a diagnostic. No PostScript interpreter is used anywhere in this project. Print to PDF from the application, or use a queue that submits PDF jobs. |
| EMF/XPS/other binary streams | Cleanly rejected (exit 5), no output file. |

Empty, corrupt, oversized (>512 MiB), and password-protected PDF jobs
fail with the shared exit-code taxonomy (2 usage, 3 missing input,
4 password, 5 unsupported, 9 internal/I/O) and leave **no** partial or
corrupt PDF behind: bytes are fully built and re-opened through the
engine for verification before the atomic write.

### Print options honoured

Where the platform exposes them, the helper honours paper size,
orientation, scaling (percent or fit-to-page), colour/grayscale/
monochrome, and copies. Paper names: Letter, Legal, A4, A3, Tabloid
(11x17), Executive, or explicit sizes such as `210x297mm`. Orientation
accepts words and IPP codes (3 portrait, 4 landscape, 5/6 reverse).
Colour accepts the spooler spellings (RGB/Color/CMYK, Gray, Mono);
CMYK is rendered as RGB with a warning.

The CUPS PPD passes job data through unchanged (`cupsFilter2` rules with
the special `-` filter): the backend receives the application's PDF or
plain text directly and the helper applies the options itself. CUPS
options the helper does not parse (for example `number-up`,
`page-ranges`, `booklet`, or `sides`/duplex) are therefore **not**
applied by a filter; the helper's own option set above is the supported
contract.

### When pages are rasterised

Raster rebuilding happens only when an option must change geometry or
colour (different paper, orientation, scale ≠ 100%, fit-to-page,
grayscale/mono, reverse orientation). The helper then reports a
warning — vector content, selectable text, and source document
structure (tags, outlines) are not preserved in rasterised pages, and
no tags are invented for them. With matching options the PDF path
preserves the source pages through the engine untouched.

### Output location and naming

- Default folder: `~/Documents/my-pdf-utils/printed`
  (`MPDFU_PRINT_OUTPUT_DIR` overrides it; `--out-dir` overrides both).
- File name: the sanitized job title (path separators and illegal
  characters removed, max 80 chars) + `.pdf`. Collisions never
  overwrite: `Title.pdf`, `Title-2.pdf`, `Title-3.pdf`, …
- Copies produce one file per copy, named by the same collision rule.

### Helper binary reference

```sh
cargo build --release -p mpdfu-conversion   # builds target/release/mpdfu-printer

mpdfu-printer --help
mpdfu-printer --version
mpdfu-printer --out-dir out --title "Report" --paper A4 \
              --orientation landscape --color grayscale job.pdf
mpdfu-printer --out-dir out --options 'media=A4 ColorModel=Gray scaling=90' -
mpdfu-printer --cups-backend <job-id> <user> <title> \
              <copies> <options> [job-file]     # CUPS backend protocol
mpdfu-printer --watch-dir <spool-dir> --out-dir <out-dir>   # Windows watcher
```

Exit codes: 0 success, 2 usage, 3 missing input, 4 password required,
5 unsupported/corrupt job, 6 output collision, 9 internal/I/O error.

## Windows

### Mechanism

Windows requires signed vendor drivers for custom kernel/user-mode
print drivers, and this project ships none — no proprietary components,
no signing. The install script therefore uses only inbox Windows
components:

1. A print queue backed by an inbox driver the script finds already
   installed (first match of `Microsoft Print to PDF` or
   `Generic / Text Only`, the two inbox drivers whose output the helper
   can process; it tries `Add-PrinterDriver` for each candidate before
   giving up). Drivers that emit EMF/XPS are deliberately not used: the
   helper does not interpret those streams.
2. A local file port whose name is the spool file
   (`%LOCALAPPDATA%\my-pdf-utils\print-spool\current.pdf`), so the
   spooler writes each finished job to that one file.
3. A per-user scheduled task ("My PDF Utils Printer Watcher", at
   logon) running the installed helper with `--watch-dir`. When the
   spool file stops changing, the helper renders it through the
   engine, writes the collision-safe PDF to the output folder, and
   removes the spool file.

The queue driver applies the print dialog's layout; the helper then
validates/re-renders the job, applies any configured options, and
owns atomic output and naming. The print dialog options are those of
the inbox driver queue; helper `--options` apply to manually invoked
or watcher-configured jobs.

### Install / verify / uninstall

```powershell
# Preview + validate (no changes, no elevation needed):
powershell -ExecutionPolicy Bypass -File tools\print\windows\install.ps1 -DryRun

# Install (elevated PowerShell: right-click -> Run as administrator):
powershell -ExecutionPolicy Bypass -File tools\print\windows\install.ps1

# Verify (no elevation needed):
powershell -ExecutionPolicy Bypass -File tools\print\windows\verify.ps1

# Uninstall (elevated); output PDFs are kept:
powershell -ExecutionPolicy Bypass -File tools\print\windows\uninstall.ps1
```

Without `-DryRun`, a non-elevated shell prints exactly what elevation
is needed and exits 2. Parameters: `-PrinterName`, `-HelperPath`,
`-InstallDir`, `-OutputDir`, `-SpoolDir`, `-DriverCandidates`.

Uninstall removes the queue, the watcher task, the spool port
registration, the installed helper copy, and any leftover spool file,
then scans for leftovers and fails if any remain. It deliberately does
**not** remove the inbox driver (shared system software, not
product-owned) and never touches the output folder.

### Windows limitations

- If the OS refuses a second queue on the inbox PDF driver, install
  fails with the driver error. The script then reports this plainly;
  re-run after checking `Get-PrinterDriver`, or remove the conflicting
  queue first. (Unverified in the authoring environment — see the
  manual matrix.)
- The local file port is a single fixed spool file: print one job,
  let the watcher consume it (a second or two), then print the next.
  Printing again while the spool file is still being written can
  overwrite the in-flight job. The watcher only processes a file
  whose size/mtime stopped changing, and failed jobs stay in the
  spool folder for inspection.
- The fixed spool file has no per-job title: watched jobs are named
  `print-job.pdf` (then `-2`, `-3`, …) unless the watcher is started
  manually with `--title` / `--options` defaults.
- The watcher runs at logon for the installing user. Jobs printed
  while that user is logged off sit in the spool file until logon.

## macOS and Linux (CUPS)

### Mechanism

A generated backend wrapper named `mpdfu` is installed into the CUPS
backend directory (`/usr/lib/cups/backend` on Linux,
`/usr/libexec/cups/backend` on macOS). The queue's device URI is
`mpdfu://localhost/`; CUPS runs the backend with the device URI as
`argv[0]`/`DEVICE_URI` and the standard arguments
`job-id user title copies options [file]`. The wrapper execs the
installed helper as
`mpdfu-printer --cups-backend --out-dir <output> "$@"` (paths are
single-quoted into the wrapper; CUPS argv is forwarded unchanged).
The PPD declares pass-through conversion rules so CUPS sends the job data
unmodified (see "Print options honoured"). No filter/helper program
beyond the backend is installed, and no PostScript interpreter is
involved: queues submit PDF or text jobs to the backend, and PostScript
jobs are rejected by the helper with a diagnostic (see troubleshooting).

Queue options come from `tools/print/cups/mpdfu.ppd` (PageSize:
Letter/Legal/A4/A3/Tabloid/Executive; ColorModel: RGB/Gray;
Orientation: Portrait/Landscape) plus the usual CUPS job options the
helper parses (`orientation-requested`, `scaling`, `fit-to-page`,
`copies`, `job-name`, …).

### Install / verify / uninstall

```sh
# Preview + validate (no changes, no root needed):
sh tools/print/cups/install.sh --dry-run

# Install (root; changes CUPS system locations):
sudo sh tools/print/cups/install.sh

# Verify (no root needed):
sh tools/print/cups/verify.sh

# Uninstall (root); output PDFs are kept:
sudo sh tools/print/cups/uninstall.sh
```

Overrides (environment): `PRINTER_NAME`, `MPDFU_PRINTER_BIN`,
`OUTPUT_DIR`, `CUPS_BACKEND_DIR`, `CUPS_PPD_DIR`, `HELPER_DEST`.
Without `--dry-run`, a non-root run explains the required `sudo` and
exits 2. Uninstall cancels remaining jobs, runs `lpadmin -x`, then
removes the backend wrapper, PPD, and helper copy **only if they still
carry the product markers** (a hand-edited file is left in place with a
warning), and finishes with a scan that fails if any product-owned
queue/backend/PPD/helper is left. The output folder is never removed.

### Permissions note (important)

CUPS backends run with restricted privileges, so writing into a
per-user home folder can fail with permission errors even though the
same print works interactively. The install script creates the
output folder and, on Linux with ACL support and an `lp` user, grants
that user access (`setfacl -m u:lp:rwx`). If jobs still fail:

- check the folder chain is traversable by the CUPS user
  (e.g. home directory execute permission), or
- point `OUTPUT_DIR` at a folder the CUPS user can write
  (re-run install with `OUTPUT_DIR=...`), and
- confirm with `sudo -u lp test -w <output-dir>` (Linux).

On macOS, if the backend cannot write, grant the CUPS daemon user
access to the output folder in Finder (Get Info → Sharing &
Permissions) or choose a shared output folder.

### macOS/Linux limitations

- PostScript jobs are rejected (no interpreter is bundled). Configure
  the sending application/CUPS chain to submit PDF; most modern
  macOS/Linux print paths already hand backends PDF.
- The PPD exposes RGB/Gray; monochrome and fit-to-page are applied
  when supplied as job options (`lp -o ...`), same parser contract.
- Backend folders differ per OS (see above); the scripts auto-detect
  and both can be overridden for packaged installs.

## Manual test matrix (release gate)

The matrix below is a **required manual release gate**. It has **not**
been executed in the authoring environment for this change: scripts
were validated with dry-runs, syntax checks, and automated helper
tests (see "What was verified automatically"), but clean-environment
prints from real applications on each OS remain unverified and must
be run before release. Do not mark rows passed without running them.

Run each row on a clean machine/VM: install with the scripts above,
print the stated document, then confirm every "Expected" check.
Record OS build, app name/version, date, and result per row.

| # | Platform | Source application | Print settings | Expected checks | Commands / evidence |
| --- | --- | --- | --- | --- | --- |
| W1 | Windows | Text editor (multi-page .txt) | Letter/A4, portrait, colour | Queue appears; PDF written to output folder; page count matches; text legible; geometry matches paper | `verify.ps1`; `cargo run -p mpdfu-cli -- inspect <out.pdf>` page count/size |
| W2 | Windows | Paint/image editor (colour picture) | A4 landscape, colour | PDF opens; picture present and in colour; landscape geometry (width > height) | `verify.ps1`; inspect geometry; open PDF and eyeball image |
| W3 | Windows | Web browser (page with text + image) | A4, grayscale (where the dialog offers it) | Pixels are grayscale; content present; no network activity | inspect + render check; network monitor shows no traffic from helper |
| W4 | Windows | Office word processor (multi-page document) | Legal or Letter, fit/scale 90% if offered | Page count/geometry match the chosen paper; no leftover spool file after processing | `verify.ps1`; inspect; spool folder empty; then `uninstall.ps1` + rescan: no queue/task/files |
| M1 | macOS | Built-in text editor (multi-page text) | A4 portrait | Queue `my-pdf-utils-printer` in Printers & Scanners; PDF in output folder; expected pages | `sh tools/print/cups/verify.sh`; `lpstat -p -d`; inspect output |
| M2 | macOS | Built-in presentation/slides app (colour slide) | A4 landscape, colour | Slide present in colour; landscape geometry | verify.sh; inspect geometry; open PDF |
| M3 | macOS | Web browser (article page) | Letter, grayscale (`-o ColorModel=Gray`) | Grayscale pixels; text present; permissions allow backend write | `lp -d my-pdf-utils-printer -o ColorModel=Gray <file>`; inspect/render |
| M4 | macOS | Office word processor (multi-page) | A4, scale/fit option | Geometry/page count as expected; uninstall removes queue/backend/PPD/helper (`sudo sh tools/print/cups/uninstall.sh`), output PDFs kept | verify.sh fails after uninstall; `lpstat` shows no queue |
| L1 | Linux | Text editor (multi-page text) | A4 portrait | Queue in print settings; PDF written; pages match | `sh tools/print/cups/verify.sh`; inspect |
| L2 | Linux | Office word processor (colour document with image) | A4 landscape, colour | Image in colour; landscape geometry | verify.sh; inspect; open PDF |
| L3 | Linux | Web browser (text + image page) | Letter, grayscale (`-o ColorModel=Gray`), copies=2 | Two output files, collision-safe names, grayscale pixels | `lp -d my-pdf-utils-printer -o copies=2 -o ColorModel=Gray <file>`; list output dir |
| L4 | Linux | Presentation app (multi-page) | Fit-to-page to A4 if offered | Content fits A4 geometry; clean uninstall (above) | verify.sh; inspect; uninstall + rescan |

For every row also confirm: no network connection is made by the
helper, no leftover temp/spool jobs remain in the output folder, and
printing works without administrator/root rights after install.

## Troubleshooting

| Symptom | Likely cause / fix |
| --- | --- |
| Install exits 2 asking for elevation | Run from an elevated PowerShell (Windows) or with `sudo` (CUPS). `-DryRun`/`--dry-run` previews without it. |
| Helper not found at install | Build it: `cargo build --release -p mpdfu-conversion`, or pass `-HelperPath` / set `MPDFU_PRINTER_BIN`. |
| Queue exists but nothing prints (Windows) | Watcher task not running: `Get-ScheduledTask`, start `My PDF Utils Printer Watcher`, check spool file stopped growing. |
| Job stuck in a CUPS queue as an error | Run `sh tools/print/cups/verify.sh`; check the queue error (`lpstat -p -l`), backend/helper execute bits, and output-folder permissions (see permissions note). |
| "PostScript" rejection (exit 5) | The app/CUPS chain submitted PostScript. Print to PDF from the app or route PDF jobs; the helper deliberately has no PostScript interpreter. |
| Job rejected as unsupported (exit 5), nothing printed | The queue/driver produced EMF, XPS, or another binary spool stream. Use a PDF-producing driver/queue, or print to PDF from the application and submit that PDF. |
| Output folder permission errors | Grant the spooler/backend user write access (CUPS permissions note) or set `OUTPUT_DIR`/`-OutputDir` elsewhere. |
| Second Windows queue refused by the OS | Inbox-driver limitation: check `Get-PrinterDriver`, remove a conflicting queue, or see the Windows limitations above. |
| File named `print-job-2.pdf` | Expected collision-safe naming: an earlier PDF with the same title exists. Nothing was overwritten. |
| Grayscale/scaled output looks rasterised | Expected: changing colour/geometry rasterises that job (warning in helper output). Matching options preserve vectors. |

## What was verified automatically

The following were executed for this change in the authoring
environment (Windows, Rust 1.88):

- Rust unit/integration tests for the helper: option parsing (CUPS and
  `--options` forms, invalid values), PDF preservation (including
  mixed page sizes), raster paper/orientation/scale/grayscale handling
  with pixel checks, text wrapping/pagination, collision naming and
  copies, atomic no-partial-output on corrupt/unsupported jobs and on
  write failures, hostile titles/text treated as data, spool-watch
  processing, CUPS argv mapping, and helper exit codes including
  stdin, CUPS-backend, and one-shot watch modes
  (`crates/mpdfu-conversion/tests/printer.rs`).
- Workspace gates: `cargo fmt --all --check`, clippy with warnings
  denied, full `cargo test --workspace`, `cargo check --workspace`,
  `cargo deny check`, and `python tools/check_workspace.py`.
- Windows script smoke:
  `powershell -ExecutionPolicy Bypass -File tools\print\windows\smoke.ps1`
  parses all three scripts, runs install/uninstall `-DryRun`, and checks
  that `verify.ps1` reports FAIL for a missing install. No administrator
  rights were needed and nothing was changed.
- CUPS script smoke: `sh tools/print/cups/smoke.sh` runs `sh -n`
  syntax checks, sandboxed dry-runs of install/uninstall with fake CUPS
  tools, and `verify.sh` against a fake healthy install and a missing
  queue. It was executed with Git Bash on Windows; executing it on real
  macOS/Linux CUPS remains part of the manual matrix.

**Not executed here:** real queue installation with elevation and
application prints on Windows, macOS, or Linux. Those rows remain
required manual release gates (see the matrix above); this change does
not claim them as passed.

## Files

| Path | Purpose |
| --- | --- |
| `crates/mpdfu-conversion/src/printer.rs` | Shared job parsing/rendering/output logic |
| `crates/mpdfu-conversion/src/bin/mpdfu-printer.rs` | Headless helper binary (file/stdin, CUPS backend, watcher) |
| `tools/print/windows/install.ps1` | Windows queue + watcher task install |
| `tools/print/windows/uninstall.ps1` | Windows queue/task/file removal |
| `tools/print/windows/verify.ps1` | Windows read-only verification |
| `tools/print/cups/install.sh` | CUPS backend/PPD/queue install (macOS/Linux) |
| `tools/print/cups/uninstall.sh` | CUPS queue/backend/PPD/helper removal |
| `tools/print/cups/verify.sh` | CUPS read-only verification |
| `tools/print/cups/mpdfu.ppd` | CUPS PPD for the virtual printer |
| `tools/print/windows/smoke.ps1` | Windows script smoke test (no admin, no changes) |
| `tools/print/cups/smoke.sh` | CUPS script smoke test (no root, no changes) |
