# Supported platforms

| Platform | Architecture | Artifact | Minimum / notes |
| --- | --- | --- | --- |
| Windows 10/11 | x64 | `.exe` installer, portable ZIP | Per-machine install needs admin. SmartScreen warns (unsigned). |
| macOS | Universal (Apple silicon + Intel) | `.dmg` app bundle | macOS 11+. Unsigned/not notarized: right-click -> Open. OCR helper architecture caveat below. |
| Linux | x86_64 | AppImage, `.deb`, `.rpm` | Built on a current Ubuntu LTS runner; glibc from that runner. GUI needs an OpenGL-capable X11/Wayland session. |

## Build requirements (from source)

- Rust 1.88.0 (pinned in `rust-toolchain.toml`; rustup installs it).
- Python 3.11+ for the verification and packaging tools.
- Linux GUI builds need `pkg-config libwayland-dev libxkbcommon-dev libx11-dev
  libgl1-mesa-dev libegl1-mesa-dev`.
- OCR tests need a local Tesseract helper and English data (`MPDFU_TESSERACT`,
  `TESSDATA_PREFIX`); packaged builds bundle them.

## Architecture notes

- The Windows build is MSVC x64.
- macOS app binaries are universal (`lipo` of aarch64 and x86_64). The OCR
  helper is taken from Homebrew on the build runner, so it is single-architecture;
  on the other architecture OCR may need Rosetta or a local helper install
  ([limitations.md](limitations.md)).
- Linux packages are x86_64. AppImage needs FUSE 2 (or
  `--appimage-extract-and-run`); `.deb` and `.rpm` target current distributions.

## Not supported

- 32-bit Windows, 32-bit Linux, and ARM Linux packages are not built.
- Mobile and web platforms are not supported.

CBR comics are supported through a local bsdtar/libarchive helper (system tar
on Windows/macOS, bundled bsdtar in the Linux packages); see
[reader.md](reader.md).

See [install.md](install.md) for package instructions and
[limitations.md](limitations.md) for feature limits.
