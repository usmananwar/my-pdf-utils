#!/bin/sh
# Uninstall the My PDF Utils virtual printer CUPS queue (macOS/Linux).
#
# Usage:
#   sh tools/print/cups/uninstall.sh [--dry-run]
#
# Environment overrides mirror install.sh: PRINTER_NAME, OUTPUT_DIR
# (kept; user PDFs are never deleted), CUPS_BACKEND_DIR, CUPS_PPD_DIR,
# HELPER_DEST, DRY_RUN=1.
#
# Removes the CUPS queue with lpadmin -x, then removes the generated
# backend wrapper and PPD only when they still carry the product
# markers (so a hand-edited or foreign file is left alone with a
# warning), and removes the installed helper copy. The output folder
# and its PDFs always stay. Root is required for the real run; the
# script explains the required elevation and exits 2 without it.
# --dry-run only prints the plan.

set -eu

DRY_RUN=${DRY_RUN:-0}
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY_RUN=1 ;;
        -h|--help)
            sed -n '2,20p' "$0"
            exit 0
            ;;
        *)
            printf 'uninstall.sh: unknown argument %s (try --dry-run or --help)\n' "$arg" >&2
            exit 2
            ;;
    esac
done

fail() {
    printf 'mpdfu-printer uninstall: ERROR: %s\n' "$*" >&2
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

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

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

BACKEND_FILE="$CUPS_BACKEND_DIR/mpdfu"
PPD_DEST="$CUPS_PPD_DIR/mpdfu.ppd"
HELPER_DEST=${HELPER_DEST:-$(dirname -- "$CUPS_BACKEND_DIR")/my-pdf-utils/mpdfu-printer}
OUTPUT_DIR=${OUTPUT_DIR:-${HOME:-}/Documents/my-pdf-utils/printed}

printf 'My PDF Utils virtual printer (CUPS) - uninstall plan\n'
printf '  Queue:    %s (lpadmin -x if present)\n' "$PRINTER_NAME"
printf '  Backend:  %s (removed only if it is the product wrapper)\n' "$BACKEND_FILE"
printf '  PPD:      %s (removed only if it is the product PPD)\n' "$PPD_DEST"
printf '  Helper:   %s (removed if present)\n' "$HELPER_DEST"
printf '  Output:   %s (always kept - user PDFs are never deleted)\n' "$OUTPUT_DIR"

if [ "$DRY_RUN" = "1" ]; then
    run lpadmin -x "$PRINTER_NAME"
    printf 'dry-run: would remove product-owned backend/PPD/helper files listed above.\n'
    printf 'Dry run: no changes made.\n'
    exit 0
fi

if [ "$(id -u)" != "0" ]; then
    fail "root privileges are required to remove CUPS queues/backends. Re-run with sudo, e.g.: sudo sh tools/print/cups/uninstall.sh  (or preview with --dry-run)."
fi

command -v lpadmin >/dev/null 2>&1 || fail "lpadmin (CUPS) not found on PATH; nothing to unregister with."

if lpstat -p "$PRINTER_NAME" >/dev/null 2>&1; then
    # Drop queued/held jobs for this queue before unregistering it so no
    # temp job files are left behind.
    if command -v cancel >/dev/null 2>&1; then
        run cancel -a "$PRINTER_NAME" || true
    fi
    run lpadmin -x "$PRINTER_NAME"
else
    printf 'Queue %s is not registered; skipping lpadmin -x.\n' "$PRINTER_NAME"
fi

if [ -f "$BACKEND_FILE" ]; then
    if grep -q 'mpdfu-printer CUPS backend' "$BACKEND_FILE"; then
        run rm -f "$BACKEND_FILE"
    else
        printf 'uninstall.sh: WARNING: %s lacks the product marker; leaving it in place.\n' "$BACKEND_FILE" >&2
    fi
fi

if [ -f "$PPD_DEST" ]; then
    if grep -q 'My PDF Utils Virtual Printer' "$PPD_DEST"; then
        run rm -f "$PPD_DEST"
    else
        printf 'uninstall.sh: WARNING: %s lacks the product marker; leaving it in place.\n' "$PPD_DEST" >&2
    fi
fi

if [ -f "$HELPER_DEST" ]; then
    run rm -f "$HELPER_DEST"
    # Remove the helper directory only when now empty.
    rmdir "$(dirname -- "$HELPER_DEST")" 2>/dev/null || true
fi

# Post-uninstall scan: fail loudly if a product-owned registration or
# file survived. Foreign files left with a warning are not our leftovers.
leftovers=0
if lpstat -p "$PRINTER_NAME" >/dev/null 2>&1; then
    printf 'uninstall.sh: ERROR: queue %s is still registered.\n' "$PRINTER_NAME" >&2
    leftovers=1
fi
if [ -f "$BACKEND_FILE" ] && grep -q 'mpdfu-printer CUPS backend' "$BACKEND_FILE"; then
    printf 'uninstall.sh: ERROR: backend wrapper %s still exists.\n' "$BACKEND_FILE" >&2
    leftovers=1
fi
if [ -f "$PPD_DEST" ] && grep -q 'My PDF Utils Virtual Printer' "$PPD_DEST"; then
    printf 'uninstall.sh: ERROR: PPD %s still exists.\n' "$PPD_DEST" >&2
    leftovers=1
fi
if [ -e "$HELPER_DEST" ]; then
    printf 'uninstall.sh: ERROR: helper copy %s still exists.\n' "$HELPER_DEST" >&2
    leftovers=1
fi
if [ "$leftovers" -ne 0 ]; then
    printf 'Uninstall incomplete: see the errors above.\n' >&2
    exit 1
fi

printf 'Uninstall complete. No queue, backend, PPD, or helper copy remains (output PDFs were kept).\n'
