#!/usr/bin/env bash
# Build the universal macOS DMG (Apple silicon + Intel app binaries).
#
# Run on macOS with Xcode command line tools, Homebrew tesseract and
# dylibbundler installed:
#
#   packaging/macos/build-dmg.sh
#
# The GUI, CLI and printer binaries are built for aarch64 and x86_64 and
# combined with lipo. The OCR helper comes from Homebrew for the runner's
# architecture; its dylibs are copied into the app and their install names
# rewritten by dylibbundler (documented limitation: the helper itself is
# single-architecture, see docs/limitations.md).
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

build_dir="${BUILD_DIR:-build/release-macos}"
stage="$build_dir/stage"
dist="$build_dir/dist"
version="${MPDFU_VERSION:-0.1.0}"
tag="${MPDFU_TAG:-v$version}"
commit="${MPDFU_COMMIT:-$(git rev-parse HEAD 2>/dev/null || echo unknown)}"
target_dir="${CARGO_TARGET_DIR:-target}"
app="$stage/my-pdf-utils.app"
contents="$app/Contents"
resources="$contents/Resources"

rm -rf "$stage" "$dist"
mkdir -p "$contents/MacOS" "$resources" "$dist"

echo "== universal Rust binaries =="
rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
for target in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --locked --release --target "$target" \
        -p mpdfu-cli -p mpdfu-gui -p mpdfu-conversion
done
for name in mpdfu my-pdf-utils mpdfu-printer; do
    lipo -create \
        "$target_dir/aarch64-apple-darwin/release/$name" \
        "$target_dir/x86_64-apple-darwin/release/$name" \
        -output "$contents/MacOS/$name-bin"
    lipo -info "$contents/MacOS/$name-bin"
done
mv "$contents/MacOS/mpdfu-printer-bin" "$contents/MacOS/mpdfu-printer"
chmod 0755 "$contents/MacOS/"*-bin "$contents/MacOS/mpdfu-printer"

echo "== OCR helper and pinned language data =="
python tools/release/fetch_ocr_assets.py --platform macos --dest "$stage/ocr"
mkdir -p "$resources/ocr"
cp -a "$stage/ocr/tessdata" "$resources/ocr/tessdata"
helper="$(brew --prefix tesseract)/bin/tesseract"
test -x "$helper" || { echo "missing Homebrew tesseract" >&2; exit 1; }
cp -L "$helper" "$resources/ocr/tesseract"
cp "$stage/ocr/helper-manifest.json" "$resources/ocr/helper-manifest.json"
chmod 0755 "$resources/ocr/tesseract"
if ! command -v dylibbundler >/dev/null 2>&1; then
    brew install dylibbundler
fi
dylibbundler -od -b \
    -x "$resources/ocr/tesseract" \
    -d "$resources/ocr/lib" \
    -p "@executable_path/lib"
if otool -L "$resources/ocr/tesseract" | grep -Eq '/(opt/homebrew|usr/local)/'; then
    echo "helper still references Homebrew paths:" >&2
    otool -L "$resources/ocr/tesseract" >&2
    exit 1
fi
helper_version="$("$helper" --version 2>&1 | head -n 1)"
helper_sha256="$(shasum -a 256 "$resources/ocr/tesseract" | cut -d' ' -f1)"

echo "== notices, SBOM and offline docs =="
python tools/verify/sbom_audit.py --out "$stage/sbom" --self-test \
    --report-json "$stage/sbom/report.json"
python tools/release/make_notices.py \
    --out "$stage/licenses/THIRD-PARTY-NOTICES.md" \
    --version "$version" --commit "$commit" \
    --ocr-notice packaging/notices/OCR-NOTICE.md
python tools/release/stage_common.py \
    --root "$contents" --prefix "Resources/" \
    --platform "macos-universal" --version "$version" --tag "$tag" --commit "$commit" \
    --notices "$stage/licenses/THIRD-PARTY-NOTICES.md" \
    --sbom "$stage/sbom" \
    --helper-version "$helper_version" --helper-sha256 "$helper_sha256" \
    --reproducible-notes "Universal Rust binaries via lipo; OCR helper from Homebrew for the runner architecture; dylibs rebased with dylibbundler."

mkdir -p "$resources/print"
cp -a tools/print/cups "$resources/print/"

install -m 0755 packaging/macos/my-pdf-utils-wrapper "$contents/MacOS/my-pdf-utils"
install -m 0755 packaging/macos/mpdfu-wrapper "$contents/MacOS/mpdfu"
sed "s/__VERSION__/$version/g" packaging/macos/Info.plist > "$contents/Info.plist"

python tools/release/audit_package.py --layout macos-app --root "$contents" \
    --version "$version" --report-json "$stage/audit-macos.json"

echo "== ad-hoc signing =="
find "$app" -type f | while read -r file; do
    if file "$file" | grep -q 'Mach-O'; then
        codesign --force --sign - --timestamp=none "$file" >/dev/null
    fi
done
# The bundle's main executable is the launcher script; sign and verify the
# Mach-O payloads instead of sealing the whole bundle.
for binary in my-pdf-utils-bin mpdfu-bin mpdfu-printer; do
    codesign --verify --strict "$contents/MacOS/$binary"
done
codesign --verify --strict "$resources/ocr/tesseract"

echo "== DMG =="
dmgroot="$stage/dmgroot"
mkdir -p "$dmgroot"
cp -a "$app" "$dmgroot/"
ln -s /Applications "$dmgroot/Applications"
cat > "$dmgroot/README.txt" <<EOF
my-pdf-utils $version

Drag my-pdf-utils.app into Applications.

The CLI is inside the app bundle. To put it on PATH:
  sudo ln -sf /Applications/my-pdf-utils.app/Contents/MacOS/mpdfu /usr/local/bin/mpdfu

This build is unsigned/not notarized. On first launch use
right-click -> Open, or allow it in System Settings -> Privacy & Security.
No network access, accounts, telemetry or automatic updates.
Offline documentation: my-pdf-utils.app/Contents/Resources/docs/index.md
EOF
hdiutil create -volname "my-pdf-utils $version" -srcfolder "$dmgroot" \
    -ov -format UDZO "$dist/my-pdf-utils-$version-macos-universal.dmg"

cp "$stage/sbom/spdx-inventory.json" "$dist/spdx-inventory.json"
cp "$stage/licenses/THIRD-PARTY-NOTICES.md" "$dist/THIRD-PARTY-NOTICES.md"
cp "$stage"/audit-*.json "$dist/" 2>/dev/null || true

python tools/release/generate_checksums.py --dir "$dist"
ls -l "$dist"
