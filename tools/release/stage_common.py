#!/usr/bin/env python3
"""Stage the shared offline documentation, licenses, SBOM and build info.

Usage (from the repository root, build time only):

    python tools/release/stage_common.py --root build/stage/linux/pkgroot \
        --prefix usr/share/doc/my-pdf-utils/ --platform linux-x86_64 \
        --version 0.1.0 --tag v0.1.0 --commit <sha> \
        --notices build/licenses/THIRD-PARTY-NOTICES.md \
        --sbom build/sbom --helper-version "tesseract 5.4.0" \
        --helper-sha256 <hex>

Copies every tracked offline document (``docs/*.md``), the README, both
project license texts, the OCR notice, the generated third-party notices,
and the SPDX inventory into ``<root>/<prefix>``. Writes ``VERSION.txt`` and a
machine-readable ``build-info.json`` (version, tag, commit, build date from
``SOURCE_DATE_EPOCH`` when set, platform, Rust version, OCR helper identity).

Requires Python 3.11+ and the standard library only.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import pathlib
import shutil
import subprocess

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]

# Files outside docs/ that shipped documentation links to. They are staged at
# the same relative path so every relative link in docs/*.md resolves offline.
REFERENCE_FILES = (
    "CONTRIBUTING.md",
    "SECURITY.md",
    "CHANGELOG.md",
    "packaging/README.md",
    "packaging/release-notes-template.md",
    "crates/mpdfu-cli/README.md",
    "tools/create/README.md",
    "tools/ocr/README.md",
    "tools/print/README.md",
    "tools/verify/redaction/README.md",
    "tools/verify/convert/README.md",
    "tools/verify/templates/manual-accessibility-audit.md",
    ".github/workflows/release.yml",
)
REFERENCE_GLOBS = ("crates/mpdfu-cli/schemas/*.json",)


def rust_version() -> str:
    proc = subprocess.run(
        ["rustc", "--version"], capture_output=True, text=True, check=False
    )
    return proc.stdout.strip() if proc.returncode == 0 else "unknown"


def build_date() -> str:
    epoch = os.environ.get("SOURCE_DATE_EPOCH")
    if epoch and epoch.isdigit():
        moment = datetime.datetime.fromtimestamp(
            int(epoch), tz=datetime.timezone.utc
        )
        return moment.strftime("%Y-%m-%dT%H:%M:%SZ")
    return datetime.datetime.now(tz=datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def copy_file(source: pathlib.Path, dest: pathlib.Path) -> None:
    if not source.is_file():
        raise SystemExit(f"missing staging source: {source}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, dest)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, help="package tree root")
    parser.add_argument("--prefix", default="", help="path prefix inside the root")
    parser.add_argument("--platform", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--tag", default="")
    parser.add_argument("--commit", default="unknown")
    parser.add_argument("--docs", default=str(REPO_ROOT / "docs"))
    parser.add_argument("--notices", required=True, help="generated THIRD-PARTY-NOTICES.md")
    parser.add_argument("--sbom", required=True, help="directory with spdx-inventory.json")
    parser.add_argument("--helper-version", default="")
    parser.add_argument("--helper-sha256", default="")
    parser.add_argument("--tessdata-release", default="4.1.0")
    parser.add_argument("--reproducible-notes", default="")
    args = parser.parse_args(argv)

    root = pathlib.Path(args.root) / args.prefix
    root.mkdir(parents=True, exist_ok=True)
    docs = pathlib.Path(args.docs)
    for doc in sorted(docs.glob("*.md")):
        copy_file(doc, root / "docs" / doc.name)
    for relative in REFERENCE_FILES:
        copy_file(REPO_ROOT / relative, root / relative)
    for pattern in REFERENCE_GLOBS:
        for source in sorted(REPO_ROOT.glob(pattern)):
            copy_file(source, root / source.relative_to(REPO_ROOT))
    copy_file(REPO_ROOT / "README.md", root / "README.md")
    copy_file(REPO_ROOT / "LICENSE-MIT", root / "licenses" / "LICENSE-MIT")
    copy_file(REPO_ROOT / "LICENSE-APACHE", root / "licenses" / "LICENSE-APACHE")
    copy_file(
        REPO_ROOT / "packaging" / "notices" / "OCR-NOTICE.md",
        root / "licenses" / "OCR-NOTICE.md",
    )
    copy_file(pathlib.Path(args.notices), root / "licenses" / "THIRD-PARTY-NOTICES.md")
    sbom = pathlib.Path(args.sbom)
    copy_file(sbom / "spdx-inventory.json", root / "sbom" / "spdx-inventory.json")
    if (sbom / "notices-manifest.json").is_file():
        copy_file(sbom / "notices-manifest.json", root / "sbom" / "notices-manifest.json")

    version_text = f"{args.version}\n"
    if args.tag:
        version_text += f"tag: {args.tag}\n"
    version_text += f"commit: {args.commit}\n"
    (root / "VERSION.txt").write_text(version_text, encoding="utf-8")

    info = {
        "name": "my-pdf-utils",
        "version": args.version,
        "tag": args.tag,
        "commit": args.commit,
        "buildDate": build_date(),
        "platform": args.platform,
        "rustc": rust_version(),
        "ocrHelper": {
            "version": args.helper_version,
            "sha256": args.helper_sha256,
            "tessdata": f"tessdata_fast {args.tessdata_release} (eng, osd)",
        },
        "license": "MIT OR Apache-2.0",
        "reproducible": {
            "toolchainPinned": (REPO_ROOT / "rust-toolchain.toml").is_file(),
            "lockfileLocked": (REPO_ROOT / "Cargo.lock").is_file(),
            "notes": args.reproducible_notes,
        },
    }
    (root / "build-info.json").write_text(
        json.dumps(info, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"staged common files under {root}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
