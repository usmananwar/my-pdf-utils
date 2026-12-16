#!/bin/sh
# Offline smoke test for the CUPS virtual-printer scripts.
#
# Usage:
#   sh tools/print/cups/smoke.sh
#
# Runs shell syntax checks, sandboxed dry-runs of install.sh and
# uninstall.sh, and a verify.sh pass/fail check against a fake installed
# layout. It never touches the real CUPS configuration, needs no root,
# and works in any POSIX shell (including Git Bash on Windows). All
# files live in a temporary directory removed on exit.

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/mpdfu-cups-smoke.XXXXXX")
trap 'rm -rf "$TMP"' EXIT HUP INT TERM

failures=0
pass() { printf 'PASS: %s\n' "$*"; }
fail() {
    printf 'FAIL: %s\n' "$*" >&2
    failures=$((failures + 1))
}

for script in install.sh uninstall.sh verify.sh; do
    if sh -n "$SCRIPT_DIR/$script"; then
        pass "syntax check $script"
    else
        fail "syntax check $script"
    fi
done

PPD="$SCRIPT_DIR/mpdfu.ppd"
if head -n 1 "$PPD" | grep -q '^\*PPD-Adobe:' && tail -n 1 "$PPD" | grep -q '^\*EndOfFile' \
    && grep -q '^\*cupsFilter2: "application/pdf' "$PPD" \
    && grep -q '^\*cupsFilter2: "text/plain' "$PPD"; then
    pass 'PPD structure and pass-through filters'
else
    fail 'PPD structure and pass-through filters'
fi

mkdir -p "$TMP/bin" "$TMP/home" "$TMP/out" "$TMP/backend" "$TMP/ppd" "$TMP/helper"

# Fake CUPS tools: the scripts only query these in the paths exercised
# here, and the real system is never touched.
cat > "$TMP/bin/lpadmin" <<'EOF'
#!/bin/sh
exit 0
EOF
cat > "$TMP/bin/lpstat" <<EOF
#!/bin/sh
case "\$1" in
    -p) [ -f "$TMP/queue-present" ] && exit 0 || exit 1 ;;
    -v) echo "device for \$2: mpdfu://localhost/"; exit 0 ;;
esac
exit 0
EOF
chmod +x "$TMP/bin/lpadmin" "$TMP/bin/lpstat"

# Force the Linux branch only when the host is neither Linux nor macOS
# (for example Git Bash on Windows); the real platform branch is kept
# everywhere else.
case "$(uname -s)" in
    Linux | Darwin) ;;
    *)
        cat > "$TMP/bin/uname" <<'EOF'
#!/bin/sh
echo Linux
EOF
        chmod +x "$TMP/bin/uname"
        ;;
esac

HELPER="$TMP/bin/mpdfu-printer"
printf '#!/bin/sh\necho "mpdfu-printer smoke"\n' > "$HELPER"
chmod +x "$HELPER"

export PATH="$TMP/bin:$PATH"
export HOME="$TMP/home"
export OUTPUT_DIR="$TMP/out"
export CUPS_BACKEND_DIR="$TMP/backend"
export CUPS_PPD_DIR="$TMP/ppd"
export HELPER_DEST="$TMP/helper/mpdfu-printer"
export MPDFU_PRINTER_BIN="$HELPER"
export PRINTER_NAME=mpdfu-smoke-printer

if sh "$SCRIPT_DIR/install.sh" --dry-run > "$TMP/install.log" 2>&1; then
    if grep -q 'Dry run: prerequisites validated' "$TMP/install.log"; then
        pass 'install.sh --dry-run'
    else
        fail 'install.sh --dry-run output'
        cat "$TMP/install.log" >&2
    fi
else
    fail 'install.sh --dry-run exit status'
    cat "$TMP/install.log" >&2
fi

if MPDFU_PRINTER_BIN="$TMP/bin/does-not-exist" sh "$SCRIPT_DIR/install.sh" --dry-run > "$TMP/install-missing.log" 2>&1; then
    fail 'install.sh must reject a missing helper binary'
else
    if grep -q 'mpdfu-printer binary not found' "$TMP/install-missing.log"; then
        pass 'install.sh rejects a missing helper binary'
    else
        fail 'install.sh missing-helper diagnostic'
        cat "$TMP/install-missing.log" >&2
    fi
fi

if [ "$(id -u)" != "0" ]; then
    if sh "$SCRIPT_DIR/install.sh" > "$TMP/install-root.log" 2>&1; then
        fail 'install.sh must require root without --dry-run'
    else
        if grep -q 'root privileges are required' "$TMP/install-root.log"; then
            pass 'install.sh explains the required elevation'
        else
            fail 'install.sh elevation diagnostic'
            cat "$TMP/install-root.log" >&2
        fi
    fi
fi

if sh "$SCRIPT_DIR/uninstall.sh" --dry-run > "$TMP/uninstall.log" 2>&1; then
    if grep -q 'Dry run: no changes made' "$TMP/uninstall.log"; then
        pass 'uninstall.sh --dry-run'
    else
        fail 'uninstall.sh --dry-run output'
        cat "$TMP/uninstall.log" >&2
    fi
else
    fail 'uninstall.sh --dry-run exit status'
    cat "$TMP/uninstall.log" >&2
fi

# Fake installed layout for verify.sh.
printf '#!/bin/sh\n# mpdfu-printer CUPS backend\n' > "$TMP/backend/mpdfu"
chmod +x "$TMP/backend/mpdfu"
cp "$SCRIPT_DIR/mpdfu.ppd" "$TMP/ppd/mpdfu.ppd"
cp "$HELPER" "$TMP/helper/mpdfu-printer"
chmod +x "$TMP/helper/mpdfu-printer"
: > "$TMP/queue-present"

if sh "$SCRIPT_DIR/verify.sh" > "$TMP/verify-ok.log" 2>&1; then
    if grep -q 'all checks passed' "$TMP/verify-ok.log"; then
        pass 'verify.sh reports the fake install healthy'
    else
        fail 'verify.sh success output'
        cat "$TMP/verify-ok.log" >&2
    fi
else
    fail 'verify.sh exit status with a healthy fake install'
    cat "$TMP/verify-ok.log" >&2
fi

rm -f "$TMP/queue-present"
if sh "$SCRIPT_DIR/verify.sh" > "$TMP/verify-fail.log" 2>&1; then
    fail 'verify.sh must fail when the queue is missing'
else
    if grep -q 'FAIL: CUPS queue exists' "$TMP/verify-fail.log"; then
        pass 'verify.sh flags a missing queue'
    else
        fail 'verify.sh missing-queue diagnostic'
        cat "$TMP/verify-fail.log" >&2
    fi
fi

if [ "$failures" -ne 0 ]; then
    printf 'smoke: %s check(s) failed.\n' "$failures" >&2
    exit 1
fi
printf 'smoke: all CUPS script checks passed.\n'
