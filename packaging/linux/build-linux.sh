#!/usr/bin/env bash
# Build the offline Linux packages: AppImage, .deb and .rpm.
#
# Run from anywhere on an Ubuntu-like x86_64 host with the GUI build
# dependencies, tesseract, rpm, fpm, squashfs-tools and librsvg installed:
#
#   packaging/linux/build-linux.sh
#
# Environment: MPDFU_VERSION, MPDFU_TAG, MPDFU_COMMIT, BUILD_DIR,
# CARGO_TARGET_DIR. Everything is staged under BUILD_DIR (default
# build/release-linux); nothing is written into the source tree.
#
# No step here runs at install time: the helper, traineddata, docs, notices
# and SBOM are copied in at build time and every installer is network-free.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

build_dir="${BUILD_DIR:-build/release-linux}"
stage="$build_dir/stage"
dist="$build_dir/dist"
appdir="$stage/AppDir"
pkgroot="$stage/pkgroot"
version="${MPDFU_VERSION:-0.1.0}"
tag="${MPDFU_TAG:-v$version}"
commit="${MPDFU_COMMIT:-$(git rev-parse HEAD 2>/dev/null || echo unknown)}"
target_dir="${CARGO_TARGET_DIR:-target}"
release_dir="$target_dir/release"

rm -rf "$stage" "$dist"
mkdir -p "$stage" "$dist"

echo "== OCR helper and pinned language data =="
python tools/release/fetch_ocr_assets.py --platform linux --dest "$stage/ocr"
helper="$(command -v tesseract)"
cp -L "$helper" "$stage/ocr/tesseract"
chmod 0755 "$stage/ocr/tesseract"
helper_version="$("$stage/ocr/tesseract" --version 2>&1 | head -n 1)"
helper_sha256="$(sha256sum "$stage/ocr/tesseract" | cut -d' ' -f1)"
echo "helper: $helper_version ($helper_sha256)"

# CBR comics are read through a local bsdtar/libarchive helper. Windows and
# macOS ship bsdtar as tar(1); on Linux we bundle it so the packaged product
# keeps the full offline feature set without relying on the host.
bsdtar_bin="$(command -v bsdtar || true)"
if [ -z "$bsdtar_bin" ]; then
    echo "bsdtar not found; install libarchive-tools (CBR helper)" >&2
    exit 1
fi

libdir="$stage/ocr/lib"
mkdir -p "$libdir"
copy_libs() {
    local binary="$1"
    ldd "$binary" 2>/dev/null | awk '/=> \// {print $3} /^[[:space:]]*\/.* \(0x/ {print $1}' |
    while read -r lib; do
        [ -f "$lib" ] || continue
        case "$(basename "$lib")" in
            linux-vdso.so.*|ld-linux*|libc.so.*|libm.so.*|libpthread.so.*|libdl.so.*|librt.so.*|libresolv.so.*)
                continue ;;
            libGL.so.*|libEGL.so.*|libGLX.so.*|libGLdispatch.so.*|libOpenGL.so.*|libdrm.so.*|libgbm.so.*)
                continue ;;
        esac
        cp -L "$lib" "$libdir/$(basename "$lib")"
    done
}
copy_libs "$stage/ocr/tesseract"
copy_libs "$bsdtar_bin"
copy_libs "$release_dir/mpdfu"
copy_libs "$release_dir/my-pdf-utils"
copy_libs "$release_dir/mpdfu-printer"
echo "bundled $(find "$libdir" -type f | wc -l) private shared libraries"

echo "== SBOM and notices =="
python tools/verify/sbom_audit.py --out "$stage/sbom" --self-test \
    --report-json "$stage/sbom/report.json"
python tools/release/make_notices.py \
    --out "$stage/licenses/THIRD-PARTY-NOTICES.md" \
    --version "$version" --commit "$commit" \
    --ocr-notice packaging/notices/OCR-NOTICE.md

populate_root() {
    local root="$1"
    mkdir -p \
        "$root/usr/bin" \
        "$root/usr/lib/my-pdf-utils/bin" \
        "$root/usr/share/applications" \
        "$root/usr/share/icons/hicolor/scalable/apps" \
        "$root/usr/share/metainfo" \
        "$root/usr/share/my-pdf-utils/print"
    install -m 0755 "$release_dir/mpdfu" "$root/usr/lib/my-pdf-utils/bin/mpdfu"
    install -m 0755 "$release_dir/my-pdf-utils" "$root/usr/lib/my-pdf-utils/bin/my-pdf-utils"
    install -m 0755 "$release_dir/mpdfu-printer" "$root/usr/lib/my-pdf-utils/bin/mpdfu-printer"
    install -m 0755 "$bsdtar_bin" "$root/usr/lib/my-pdf-utils/bin/bsdtar"
    cp -a "$stage/ocr/." "$root/usr/lib/my-pdf-utils/ocr/"
    install -m 0755 packaging/linux/mpdfu-wrapper "$root/usr/bin/mpdfu"
    install -m 0755 packaging/linux/my-pdf-utils-wrapper "$root/usr/bin/my-pdf-utils"
    install -m 0644 packaging/linux/my-pdf-utils.desktop \
        "$root/usr/share/applications/my-pdf-utils.desktop"
    install -m 0644 packaging/linux/my-pdf-utils.svg \
        "$root/usr/share/icons/hicolor/scalable/apps/my-pdf-utils.svg"
    install -m 0644 packaging/linux/io.github.usmananwar.my_pdf_utils.metainfo.xml \
        "$root/usr/share/metainfo/io.github.usmananwar.my_pdf_utils.metainfo.xml"
    cp -a tools/print/cups "$root/usr/share/my-pdf-utils/print/"
    python tools/release/stage_common.py \
        --root "$root" --prefix "usr/share/doc/my-pdf-utils/" \
        --platform "linux-x86_64" --version "$version" --tag "$tag" --commit "$commit" \
        --notices "$stage/licenses/THIRD-PARTY-NOTICES.md" \
        --sbom "$stage/sbom" \
        --helper-version "$helper_version" --helper-sha256 "$helper_sha256" \
        --reproducible-notes "Ubuntu runner; distro Tesseract/leptonica versions vary by runner image; pinned tessdata and Rust toolchain/lockfile."
}

echo "== AppDir =="
populate_root "$appdir"
install -m 0755 packaging/linux/AppRun "$appdir/AppRun"
install -m 0644 packaging/linux/my-pdf-utils.desktop "$appdir/my-pdf-utils.desktop"
install -m 0644 packaging/linux/my-pdf-utils.svg "$appdir/my-pdf-utils.svg"
cp packaging/linux/my-pdf-utils.svg "$appdir/.DirIcon"
if command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w 256 -h 256 packaging/linux/my-pdf-utils.svg -o "$appdir/my-pdf-utils.png"
    cp "$appdir/my-pdf-utils.png" "$appdir/.DirIcon"
fi

python tools/release/audit_package.py --layout linux-appdir --root "$appdir" \
    --version "$version" --report-json "$stage/audit-appdir.json"

echo "== AppImage =="
tool="$stage/tools/appimagetool-x86_64.AppImage"
mkdir -p "$stage/tools"
python - "$tool" <<'PY'
import json, pathlib, sys, urllib.request
pins = json.loads(pathlib.Path("packaging/pins.json").read_text(encoding="utf-8"))["appimagetool"]
dest = pathlib.Path(sys.argv[1])
request = urllib.request.Request(pins["url"], headers={"User-Agent": "my-pdf-utils-packaging/0.1"})
with urllib.request.urlopen(request, timeout=120) as response, dest.open("wb") as handle:
    handle.write(response.read())
PY
expected_appimagetool_sha="$(python -c 'import json;print(json.load(open("packaging/pins.json"))["appimagetool"]["sha256"])')"
echo "$expected_appimagetool_sha  $tool" | sha256sum -c -
chmod +x "$tool"
# appimagetool passes explicit mksquashfs timestamps; mksquashfs refuses those
# when SOURCE_DATE_EPOCH is also set, so scope the epoch variable out here.
(
    unset SOURCE_DATE_EPOCH
    ARCH=x86_64 "$tool" --appimage-extract-and-run "$appdir" \
        "$dist/my-pdf-utils-$version-linux-x86_64.AppImage"
)

echo "== deb/rpm tree =="
populate_root "$pkgroot"
python tools/release/audit_package.py --layout linux-prefix --root "$pkgroot" \
    --version "$version" --report-json "$stage/audit-prefix.json"

common_fpm=(
    -s dir -C "$pkgroot"
    -n my-pdf-utils -v "$version" --iteration 1
    --license "MIT OR Apache-2.0"
    --vendor "my-pdf-utils contributors"
    --maintainer "my-pdf-utils contributors"
    --url "https://github.com/usmananwar/my-pdf-utils"
    --description "Offline PDF utility suite: CLI mpdfu and desktop GUI, bundled OCR helper and English data, reader, batch and security tools."
)
fpm "${common_fpm[@]}" -t deb -a amd64 \
    --deb-no-default-config-files \
    -p "$dist/my-pdf-utils_${version}_amd64.deb" usr
fpm "${common_fpm[@]}" -t rpm -a x86_64 \
    --directories /usr/lib/my-pdf-utils \
    --directories /usr/share/doc/my-pdf-utils \
    --directories /usr/share/my-pdf-utils \
    -p "$dist/my-pdf-utils-${version}-1.x86_64.rpm" usr

cp "$stage/sbom/spdx-inventory.json" "$dist/spdx-inventory.json"
cp "$stage/licenses/THIRD-PARTY-NOTICES.md" "$dist/THIRD-PARTY-NOTICES.md"
cp "$stage"/audit-*.json "$dist/" 2>/dev/null || true

python tools/release/generate_checksums.py --dir "$dist"
echo "== artifacts =="
ls -l "$dist"
