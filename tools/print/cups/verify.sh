#!/bin/sh
# Verify the My PDF Utils virtual printer CUPS installation.
#
# Usage:
#   sh tools/print/cups/verify.sh
#
# Read-only; no root needed. Environment overrides mirror install.sh:
# PRINTER_NAME, OUTPUT_DIR, CUPS_BACKEND_DIR, CUPS_PPD_DIR,
# HELPER_DEST, MPDFU_PRINTER_BIN. Prints PASS/FAIL per check and exits
# 1 if any required check fails, 0 otherwise.

set -u

for arg in "$@"; do
    case "$arg" in
        -h|--help)
            sed -n '2,14p' "$0"
            exit 0
            ;;
        *)
            printf 'verify.sh: unknown argument %s (try --help)\n' "$arg" >&2
            exit 2
            ;;
    esac
done

failures=0
pass() { printf 'PASS: %s (%s)\n' "$1" "$2"; }
fail() {
    printf 'FAIL: %s (%s)\n' "$1" "$2" >&2
    failures=$((failures + 1))
}

PRINTER_NAME=${PRINTER_NAME:-my-pdf-utils-printer}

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
        printf 'verify.sh: unsupported operating system %s\n' "$OS_NAME" >&2
        exit 2
        ;;
esac

BACKEND_FILE="$CUPS_BACKEND_DIR/mpdfu"
PPD_DEST="$CUPS_PPD_DIR/mpdfu.ppd"
HELPER_DEST=${HELPER_DEST:-$(dirname -- "$CUPS_BACKEND_DIR")/my-pdf-utils/mpdfu-printer}
OUTPUT_DIR=${OUTPUT_DIR:-${HOME:-}/Documents/my-pdf-utils/printed}

if command -v lpstat >/dev/null 2>&1 && lpstat -p "$PRINTER_NAME" >/dev/null 2>&1; then
    pass 'CUPS queue exists' "$PRINTER_NAME"
    uri=$(lpstat -v "$PRINTER_NAME" 2>/dev/null || true)
    case "$uri" in
        *mpdfu:*) pass 'queue device URI uses the mpdfu backend' "$uri" ;;
        *) fail 'queue device URI uses the mpdfu backend' "${uri:-no URI reported}" ;;
    esac
else
    fail 'CUPS queue exists' "lpstat cannot find queue '$PRINTER_NAME'"
fi

if [ -x "$BACKEND_FILE" ] && grep -q 'mpdfu-printer CUPS backend' "$BACKEND_FILE" 2>/dev/null; then
    pass 'backend wrapper installed' "$BACKEND_FILE"
else
    fail 'backend wrapper installed' "$BACKEND_FILE missing or not product-owned"
fi

if [ -f "$PPD_DEST" ] && grep -q 'My PDF Utils Virtual Printer' "$PPD_DEST" 2>/dev/null; then
    pass 'PPD installed' "$PPD_DEST"
else
    fail 'PPD installed' "$PPD_DEST missing or not product-owned"
fi

# The generated wrapper execs HELPER_DEST; also accept a source
# override (MPDFU_PRINTER_BIN) used by dry-run/development setups.
if [ -x "$HELPER_DEST" ]; then
    if "$HELPER_DEST" --version >/dev/null 2>&1; then
        pass 'helper executable runs' "$HELPER_DEST"
    else
        fail 'helper executable runs' "$HELPER_DEST --version failed"
    fi
elif [ -n "${MPDFU_PRINTER_BIN:-}" ] && [ -x "${MPDFU_PRINTER_BIN:-}" ]; then
    pass 'helper executable runs' "$MPDFU_PRINTER_BIN"
else
    fail 'helper executable runs' "$HELPER_DEST missing or not executable"
fi

if [ -d "$OUTPUT_DIR" ] && [ -w "$OUTPUT_DIR" ]; then
    pass 'output folder exists and is writable' "$OUTPUT_DIR"
else
    fail 'output folder exists and is writable' "$OUTPUT_DIR"
fi

if [ "$failures" -gt 0 ]; then
    printf 'verify: %s check(s) failed.\n' "$failures" >&2
    exit 1
fi
printf 'verify: all checks passed.\n'
exit 0
