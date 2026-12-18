#!/usr/bin/env bash
# Install/uninstall smoke test for the Linux .rpm inside a clean Fedora
# container (Docker is available on the GitHub Linux runner).
#
#   packaging/linux/smoke-rpm.sh <dist-dir> [version] [image]
#
# The container is ephemeral (--rm): the package is installed from the local
# RPM file with repository metadata disabled, exercised (CLI and GUI launch,
# bundled-helper OCR, reinstall), then removed, and the installed paths are
# asserted gone. No host files are modified; the only mounts are the read-only
# artifact directory and the read-only OCR fixture. Exits non-zero on the
# first real failure.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

dist="${1:?usage: smoke-rpm.sh <dist-dir> [version] [image]}"
version="${2:-0.1.0}"
image="${3:-fedora:45}"

command -v docker >/dev/null 2>&1 || {
    echo "FAIL: docker is required for the RPM container smoke" >&2
    exit 1
}
dist="$(cd "$dist" && pwd)"
rpm_file="$(find "$dist" -maxdepth 1 -name "my-pdf-utils-${version}-*.rpm" -print -quit)"
test -n "$rpm_file" || {
    echo "FAIL: .rpm for version $version not found in $dist" >&2
    exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

python tools/verify/fixtures.py build --out "$work/fixtures" --categories ocr >/dev/null
test -f "$work/fixtures/ocr-01.png" || {
    echo "FAIL: OCR fixture missing" >&2
    exit 1
}

docker run --rm \
    -v "$dist:/pkg:ro" \
    -v "$work/fixtures:/fixtures:ro" \
    "$image" bash -lc '
set -euo pipefail

rpm_file="$(find /pkg -maxdepth 1 -name "my-pdf-utils-*.rpm" -print -quit)"
test -n "$rpm_file"
name="$(rpm -qp --qf "%{NAME}" "$rpm_file")"
version="$(rpm -qp --qf "%{VERSION}" "$rpm_file")"
echo "== Fedora RPM smoke: $name $version =="
cat /etc/fedora-release
rpm -qip "$rpm_file"

echo "== install (repositories disabled: the RPM is self-contained) =="
# Container images ship tsflags=nodocs, which silently drops the offline
# documentation this smoke asserts. Clear it in the throwaway container only.
if grep -q "^tsflags=.*nodocs" /etc/dnf/dnf.conf 2>/dev/null; then
    sed -i "/^tsflags=.*nodocs/d" /etc/dnf/dnf.conf
    echo "NOTE: cleared tsflags=nodocs from the container dnf.conf"
fi
dnf install -y --disable-repo="*" --nogpgcheck "$rpm_file"

for path in \
    /usr/bin/mpdfu \
    /usr/bin/my-pdf-utils \
    /usr/lib/my-pdf-utils/bin/mpdfu \
    /usr/lib/my-pdf-utils/bin/my-pdf-utils \
    /usr/lib/my-pdf-utils/ocr/tesseract \
    /usr/lib/my-pdf-utils/ocr/tessdata/eng.traineddata \
    /usr/share/applications/my-pdf-utils.desktop \
    /usr/share/icons/hicolor/scalable/apps/my-pdf-utils.svg \
    /usr/share/metainfo/io.github.usmananwar.my_pdf_utils.metainfo.xml \
    /usr/share/doc/my-pdf-utils; do
    test -e "$path" || { echo "FAIL: missing installed file: $path" >&2; exit 1; }
done

echo "== launch =="
mpdfu --version
help="$(mpdfu --help)"
grep -q ocr <<< "$help"
my-pdf-utils --version
my-pdf-utils --smoke-exit

echo "== OCR through the bundled helper and English data =="
mpdfu ocr /fixtures/ocr-01.png --orientation off --out /tmp/rpm-ocr.pdf --json > /tmp/rpm-ocr.json
test -f /tmp/rpm-ocr.pdf
grep -Eq "\"ok\"[[:space:]]*:[[:space:]]*true" /tmp/rpm-ocr.json
grep -Eq "\"words\"[[:space:]]*:[[:space:]]*[1-9][0-9]*" /tmp/rpm-ocr.json
echo "PASS: OCR through the bundled helper and English data"

echo "== reinstall (upgrade path) =="
dnf install -y --disable-repo="*" --nogpgcheck "$rpm_file"
mpdfu --version

echo "== remove =="
dnf remove -y "$name"
# Drop the shell command cache before asserting the binary is gone.
hash -r
if rpm -q "$name" >/dev/null 2>&1; then
    echo "FAIL: rpm -q still finds $name after removal" >&2
    exit 1
fi
if command -v mpdfu >/dev/null 2>&1; then
    echo "FAIL: mpdfu is still on PATH after removal" >&2
    exit 1
fi
for path in \
    /usr/bin/mpdfu \
    /usr/bin/my-pdf-utils \
    /usr/lib/my-pdf-utils \
    /usr/share/my-pdf-utils \
    /usr/share/applications/my-pdf-utils.desktop \
    /usr/share/icons/hicolor/scalable/apps/my-pdf-utils.svg \
    /usr/share/metainfo/io.github.usmananwar.my_pdf_utils.metainfo.xml \
    /usr/share/doc/my-pdf-utils; do
    if [ -e "$path" ]; then
        echo "FAIL: uninstall left $path" >&2
        exit 1
    fi
done
echo "PASS: Fedora RPM install, launch, OCR, reinstall and uninstall are clean"
'
echo "PASS: Fedora RPM container smoke complete ($image)"
