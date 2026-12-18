#!/usr/bin/env bash
# Install/uninstall/offline smoke test for the Linux artifacts.
#
#   packaging/linux/smoke-install.sh <dist-dir> [version]
#
# Runs the AppImage (extracted, no FUSE), installs and removes the .deb with
# dpkg, checks metadata of the .rpm, and exercises CLI help/version plus a real
# OCR round trip through the bundled helper and English data. The .rpm
# install/uninstall smoke runs separately in a Fedora container
# (packaging/linux/smoke-rpm.sh). The OCR check runs inside `unshare -n` when
# the host allows an unprivileged network namespace; otherwise it runs normally
# and prints that the hard isolation check was skipped (the same PENDING policy
# as tools/verify/offline_audit.py). Exits non-zero on the first real failure.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

dist="${1:?usage: smoke-install.sh <dist-dir> [version]}"
version="${2:-0.1.0}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "PASS: $*"; }

run_offline() {
    if unshare -n true 2>/dev/null; then
        unshare -n "$@"
    else
        echo "NOTE: unprivileged network namespace unavailable; running without hard isolation" >&2
        "$@"
    fi
}

python tools/verify/fixtures.py build --out "$work/fixtures" --categories ocr >/dev/null
sample="$work/fixtures/ocr-01.png"
test -f "$sample" || fail "OCR fixture missing"

ocr_check() {
    local label="$1"
    shift
    local out="$work/${label}.pdf"
    local json="$work/${label}.json"
    run_offline "$@" ocr "$sample" --orientation off --out "$out" --json >"$json"
    test -f "$out" || fail "$label: OCR wrote no output"
    python - "$json" "$label" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
words = data.get("result", {}).get("words", 0)
if not data.get("ok") or words <= 0:
    raise SystemExit(f"{sys.argv[2]}: OCR result not ok or no words: {data.get('result')}")
print(f"PASS: {sys.argv[2]}: OCR recognized {words} words")
PY
}

echo "== AppImage =="
appimage="$(find "$dist" -maxdepth 1 -name "my-pdf-utils-$version-linux-x86_64.AppImage" -print -quit 2>/dev/null)"
test -n "$appimage" || fail "AppImage not found in $dist"
chmod +x "$appimage"
"$appimage" --appimage-extract-and-run --cli --version
"$appimage" --appimage-extract-and-run --version
"$appimage" --appimage-extract-and-run --smoke-exit
"$appimage" --appimage-extract-and-run --cli --help | grep -q "ocr"
ocr_check appimage "$appimage" --appimage-extract-and-run --cli
pass "AppImage runs, CLI/GUI respond, OCR works"

echo "== deb =="
deb="$(find "$dist" -maxdepth 1 -name "my-pdf-utils_${version}_amd64.deb" -print -quit 2>/dev/null)"
test -n "$deb" || fail ".deb not found in $dist"
sudo dpkg -i "$deb" >/dev/null
trap 'sudo dpkg -r my-pdf-utils >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
mpdfu --version
mpdfu --help | grep -q "batch"
my-pdf-utils --version
my-pdf-utils --smoke-exit
ocr_check deb mpdfu
MPDFU_PRINTER_BIN=/usr/lib/my-pdf-utils/bin/mpdfu-printer \
    sh /usr/share/my-pdf-utils/print/cups/install.sh --dry-run >/dev/null
pass "CUPS printer install dry-run"
sudo dpkg -i "$deb" >/dev/null
mpdfu --version
pass "deb reinstall over an existing package works"
sudo dpkg -r my-pdf-utils >/dev/null
test ! -e /usr/bin/mpdfu || fail "uninstall left /usr/bin/mpdfu"
test ! -e /usr/lib/my-pdf-utils || fail "uninstall left /usr/lib/my-pdf-utils"
pass "deb install, launch, OCR and uninstall are clean"

echo "== rpm metadata =="
rpm_file="$(find "$dist" -maxdepth 1 -name "my-pdf-utils-$version-1.x86_64.rpm" -print -quit 2>/dev/null)"
test -n "$rpm_file" || fail ".rpm not found in $dist"
if command -v rpm >/dev/null 2>&1; then
    rpm -qip "$rpm_file" | head -n 12
    rpm -qlp "$rpm_file" | grep -q "/usr/bin/mpdfu"
    pass "rpm metadata and file list"
else
    echo "NOTE: rpm tool unavailable; .rpm not inspected" >&2
fi
