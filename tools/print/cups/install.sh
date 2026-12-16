#!/bin/sh
# Install the My PDF Utils virtual printer CUPS queue (macOS/Linux).
#
# Usage:
#   sh tools/print/cups/install.sh [--dry-run]
#
# Environment overrides:
#   PRINTER_NAME        Queue name (default: my-pdf-utils-printer)
#   MPDFU_PRINTER_BIN   Built mpdfu-printer binary to install
#                       (default: <repo>/target/release/mpdfu-printer,
#                        then the debug build)
#   OUTPUT_DIR          Finished PDFs folder
#                       (default: ~/Documents/my-pdf-utils/printed)
#   CUPS_BACKEND_DIR    CUPS backend folder (auto: Linux
#                       /usr/lib/cups/backend, macOS
#                       /usr/libexec/cups/backend)
#   CUPS_PPD_DIR        CUPS model folder (auto: Linux
#                       /usr/share/cups/model, macOS
#                       /Library/Printers/PPDs/Contents/Resources)
#   HELPER_DEST         Installed helper path (default:
#                       <backend-dir>/../my-pdf-utils/mpdfu-printer)
#   DRY_RUN=1           Same as --dry-run
#
# The script installs a small generated backend wrapper named "mpdfu"
# into the CUPS backend directory plus the mpdfu.ppd PPD, then creates
# the queue with lpadmin. The backend execs the installed helper with
# the standard CUPS backend arguments; the helper writes finished PDFs
# to OUTPUT_DIR. No network access is used, and job data is never
# interpolated into a shell command (paths are single-quoted into the
# generated wrapper).
#
# CUPS system changes need root: without euid 0 the script explains
# the required elevation and exits 2. With --dry-run it only validates
# prerequisites (helper binary, PPD, lpadmin) and prints the plan.
#
# Normal printing never needs administrator rights; only install and
# uninstall touch CUPS system locations.

set -eu

DRY_RUN=${DRY_RUN:-0}
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY_RUN=1 ;;
        -h|--help)
            sed -n '2,30p' "$0"
            exit 0
            ;;
        *)
            printf 'install.sh: unknown argument %s (try --dry-run or --help)\n' "$arg" >&2
            exit 2
            ;;
    esac
done

fail() {
    printf 'mpdfu-printer install: ERROR: %s\n' "$*" >&2
    exit 2
}

run() {
    if [ "$DRY_RUN" = "1" ]; then
        printf 'dry-run:'
        for a in "$@"; do printf ' [%s]' "$a"; done
        printf '\n'
    else
        printf '+'
        for a in "$@"; do printf ' %s' "$a"; done
        printf '\n'
        "$@"
    fi
}

# Single-quote a value for generated shell code (no eval anywhere).
quote_sh() {
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)

PRINTER_NAME=${PRINTER_NAME:-my-pdf-utils-printer}
case "$PRINTER_NAME" in
    ''|*[!A-Za-z0-9_-]*)
        fail "PRINTER_NAME '$PRINTER_NAME' is not usable: use letters, digits, '-' or '_' only."
        ;;
esac

OS_NAME=$(uname -s)
case "$OS_NAME" in
    Linux)
        CUPS_BACKEND_DIR=${CUPS_BACKEND_DIR:-/usr/lib/cups/backend}
        CUPS_PPD_DIR=${CUPS_PPD_DIR:-/usr/share/cups/model}
        ;;
    Darwin)
        CUPS_BACKEND_DIR=${CUPS_BACKEND_DIR:-/usr/libexec/cups/backend}
        CUPS_PPD_DIR=${CUPS_PPD_DIR:-/Library/Printers/PPDs/Contents/Resources}
        ;;
    *)
        fail "unsupported operating system '$OS_NAME': this script targets Linux/macOS CUPS (see tools/print/README.md)."
        ;;
esac

HELPER_SRC=${MPDFU_PRINTER_BIN:-}
if [ -z "$HELPER_SRC" ]; then
    for candidate in "$REPO_ROOT/target/release/mpdfu-printer" "$REPO_ROOT/target/debug/mpdfu-printer"; do
        if [ -x "$candidate" ]; then
            HELPER_SRC=$candidate
            break
        fi
    done
fi
[ -n "$HELPER_SRC" ] && [ -x "$HELPER_SRC" ] || \
    fail "mpdfu-printer binary not found or not executable. Build it first: cargo build --release -p mpdfu-conversion (or set MPDFU_PRINTER_BIN)."

PPD_SRC="$SCRIPT_DIR/mpdfu.ppd"
[ -f "$PPD_SRC" ] || fail "PPD file missing: $PPD_SRC"
command -v lpadmin >/dev/null 2>&1 || \
    fail "lpadmin (CUPS) not found on PATH; install the CUPS printing system first."

[ -n "${HOME:-}" ] || fail "HOME is not set; cannot choose a default output directory (set OUTPUT_DIR)."
OUTPUT_DIR=${OUTPUT_DIR:-$HOME/Documents/my-pdf-utils/printed}
BACKEND_FILE="$CUPS_BACKEND_DIR/mpdfu"
PPD_DEST="$CUPS_PPD_DIR/mpdfu.ppd"
HELPER_DEST=${HELPER_DEST:-$(dirname -- "$CUPS_BACKEND_DIR")/my-pdf-utils/mpdfu-printer}

printf 'My PDF Utils virtual printer (CUPS) - install plan\n'
printf '  Queue:    %s\n' "$PRINTER_NAME"
printf '  Helper:   %s -> %s\n' "$HELPER_SRC" "$HELPER_DEST"
printf '  Backend:  %s (wrapper invoking --cups-backend)\n' "$BACKEND_FILE"
printf '  PPD:      %s\n' "$PPD_DEST"
printf '  Output:   %s\n' "$OUTPUT_DIR"

if [ "$DRY_RUN" = "1" ]; then
    run install -m 0755 "$HELPER_SRC" "$HELPER_DEST"
    run install -m 0644 "$PPD_SRC" "$PPD_DEST"
    printf 'dry-run: would generate backend wrapper %s exec-ing the helper with --out-dir %s\n' "$BACKEND_FILE" "$OUTPUT_DIR"
    run lpadmin -p "$PRINTER_NAME" -E -v mpdfu://localhost/ -m "$PPD_DEST" -o media=A4 -o ColorModel=RGB
    if command -v cupsaccept >/dev/null 2>&1; then run cupsaccept "$PRINTER_NAME"; fi
    if command -v cupsenable >/dev/null 2>&1; then run cupsenable "$PRINTER_NAME"; fi
    printf 'Dry run: prerequisites validated; no changes made.\n'
    exit 0
fi

if [ "$(id -u)" != "0" ]; then
    fail "root privileges are required to install CUPS backends/queues. Re-run with sudo, e.g.: sudo sh tools/print/cups/install.sh  (or preview with --dry-run)."
fi

run install -d -m 0755 "$(dirname -- "$HELPER_DEST")" "$CUPS_BACKEND_DIR" "$CUPS_PPD_DIR"
run install -d -m 0755 "$OUTPUT_DIR"
run install -m 0755 "$HELPER_SRC" "$HELPER_DEST"
run install -m 0644 "$PPD_SRC" "$PPD_DEST"

# Generate the CUPS backend wrapper. Paths are single-quoted; the
# wrapper forwards CUPS' own argv ("$@") to the helper unchanged.
TMP_BACKEND=$(mktemp "${TMPDIR:-/tmp}/mpdfu-backend.XXXXXX")
trap 'rm -f "$TMP_BACKEND"' EXIT HUP INT TERM
{
    printf '#!/bin/sh\n'
    printf '# mpdfu-printer CUPS backend (product-owned; generated by tools/print/cups/install.sh)\n'
    printf 'exec %s --cups-backend --out-dir %s "$@"\n' "$(quote_sh "$HELPER_DEST")" "$(quote_sh "$OUTPUT_DIR")"
} > "$TMP_BACKEND"
run install -m 0755 "$TMP_BACKEND" "$BACKEND_FILE"
rm -f "$TMP_BACKEND"
trap - EXIT HUP INT TERM

run lpadmin -p "$PRINTER_NAME" -E -v mpdfu://localhost/ -m "$PPD_DEST" -o media=A4 -o ColorModel=RGB
if command -v cupsaccept >/dev/null 2>&1; then run cupsaccept "$PRINTER_NAME"; fi
if command -v cupsenable >/dev/null 2>&1; then run cupsenable "$PRINTER_NAME"; fi

# CUPS backends run with restricted privileges and may need write
# access to the per-user output folder. Grant it explicitly where the
# platform supports ACLs; otherwise print the manual step.
if command -v setfacl >/dev/null 2>&1 && id lp >/dev/null 2>&1; then
    if ! setfacl -m u:lp:rwx "$OUTPUT_DIR" 2>/dev/null; then
        printf 'install.sh: WARNING: could not grant the CUPS lp user access to %s; see the permissions notes in tools/print/README.md.\n' "$OUTPUT_DIR" >&2
    fi
else
    printf 'install.sh: NOTE: if jobs fail writing to %s, grant the CUPS daemon user access (see tools/print/README.md, permissions).\n' "$OUTPUT_DIR" >&2
fi

printf 'Installed CUPS queue %s. Verifying...\n' "$PRINTER_NAME"
PRINTER_NAME="$PRINTER_NAME" OUTPUT_DIR="$OUTPUT_DIR" CUPS_BACKEND_DIR="$CUPS_BACKEND_DIR" CUPS_PPD_DIR="$CUPS_PPD_DIR" HELPER_DEST="$HELPER_DEST" \
    sh "$SCRIPT_DIR/verify.sh"
printf 'Install complete. Print from any application to queue %s; PDFs appear in %s.\n' "$PRINTER_NAME" "$OUTPUT_DIR"
