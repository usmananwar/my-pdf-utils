#!/usr/bin/env bash
# Install/launch/offline smoke test for the macOS DMG.
#
#   packaging/macos/smoke-install.sh <dmg> [version]
#
# Mounts the DMG read-only, copies the app to a temporary directory, detaches,
# then runs the GUI/CLI version and headless smoke paths, a real OCR round
# trip through the bundled helper, and the CUPS printer script dry-run. When
# available, `sandbox-exec` denies network access for the OCR run so the check
# is a hard egress block rather than a best effort.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

dmg="${1:?usage: smoke-install.sh <dmg> [version]}"
work="$(mktemp -d)"
mountpoint="$work/mnt"
attached=0
cleanup() {
    if [ "$attached" = 1 ]; then hdiutil detach "$mountpoint" -quiet || true; fi
    rm -rf "$work"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "PASS: $*"; }

mkdir -p "$mountpoint"
hdiutil attach -nobrowse -readonly -mountpoint "$mountpoint" "$dmg" >/dev/null
attached=1
cp -R "$mountpoint/my-pdf-utils.app" "$work/"
hdiutil detach "$mountpoint" -quiet
attached=0

app="$work/my-pdf-utils.app/Contents"
helper="$app/Resources/ocr/tesseract"
test -x "$helper" || fail "bundled OCR helper missing"
if otool -L "$helper" | grep -Eq '/(opt/homebrew|usr/local)/'; then
    fail "OCR helper still links Homebrew paths"
fi
pass "OCR helper is self-contained"

run_offline() {
    if command -v sandbox-exec >/dev/null 2>&1; then
        sandbox-exec -p '(version 1)(allow default)(deny network*)' "$@"
    else
        echo "NOTE: sandbox-exec unavailable; running without a hard egress block" >&2
        "$@"
    fi
}

"$app/MacOS/mpdfu" --version
"$app/MacOS/mpdfu" --help | grep -q "ocr"
mkdir -p "$work/bin"
ln -s "$app/MacOS/mpdfu" "$work/bin/mpdfu"
PATH="$work/bin:$PATH" mpdfu --version
"$app/MacOS/my-pdf-utils" --version
"$app/MacOS/my-pdf-utils" --smoke-exit
pass "CLI and GUI launch (including a symlinked CLI)"

python tools/verify/fixtures.py build --out "$work/fixtures" --categories ocr >/dev/null
sample="$work/fixtures/ocr-01.png"
run_offline "$app/MacOS/mpdfu" ocr "$sample" --orientation off \
    --out "$work/ocr.pdf" --json > "$work/ocr.json"
python - "$work/ocr.json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
words = data.get("result", {}).get("words", 0)
if not data.get("ok") or words <= 0:
    raise SystemExit(f"OCR failed or recognized no words: {data.get('result')}")
print(f"PASS: OCR recognized {words} words")
PY

MPDFU_PRINTER_BIN="$app/MacOS/mpdfu-printer" sh "$app/Resources/print/cups/install.sh" --dry-run >/dev/null
pass "CUPS printer install dry-run"

rm -rf "$work/my-pdf-utils.app"
test ! -e "$work/my-pdf-utils.app" || fail "app bundle left behind after removal"
pass "uninstall (drag to Trash equivalent) removes the bundle"
