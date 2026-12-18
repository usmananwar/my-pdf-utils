#!/usr/bin/env python3
"""Audit the contents of a staged installer/package tree.

Usage (from the repository root, build time only):

    python tools/release/audit_package.py --layout windows --root build/stage/windows/app
    python tools/release/audit_package.py --layout macos-app --root build/stage/macos/my-pdf-utils.app/Contents
    python tools/release/audit_package.py --layout linux-prefix --root build/stage/linux/pkgroot
    python tools/release/audit_package.py --layout linux-appdir --root build/stage/linux/AppDir

Verifies that every required binary, OCR helper/data file, offline document,
license text, SBOM and build-info file is present and non-empty; that Unix
executables carry the executable bit; that the bundled English data looks
real; and that shipped install/runtime scripts contain no downloader or
auto-updater commands. Docs and notices are exempt from the marker scan
because they legitimately describe the offline policy.

Exits 0 when every check passes, 1 otherwise. Writes an optional JSON report
with --report-json. Requires Python 3.11+ and the standard library only.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import stat
import sys

COMMON_DOCS = [
    "docs/index.md",
    "docs/install.md",
    "docs/user-guide.md",
    "docs/cli.md",
    "docs/limitations.md",
    "docs/privacy.md",
    "docs/accessibility.md",
    "docs/platforms.md",
    "docs/updating.md",
]
COMMON_LICENSES = [
    "licenses/LICENSE-MIT",
    "licenses/LICENSE-APACHE",
    "licenses/THIRD-PARTY-NOTICES.md",
    "licenses/OCR-NOTICE.md",
]
COMMON_SBOM = ["sbom/spdx-inventory.json", "sbom/notices-manifest.json"]
COMMON_ROOT = ["README.md", "VERSION.txt", "build-info.json"]

LAYOUTS: dict[str, dict] = {
    "windows": {
        "prefix": "",
        "executables": [],
        "required": [
            "bin/mpdfu.exe",
            "bin/my-pdf-utils.exe",
            "bin/mpdfu-printer.exe",
            "ocr/tesseract.exe",
            "ocr/tessdata/eng.traineddata",
            "ocr/tessdata/osd.traineddata",
            "ocr/tessdata/configs/tsv",
            "ocr/helper-manifest.json",
            "print/windows/install.ps1",
            "print/windows/uninstall.ps1",
            "print/windows/verify.ps1",
        ],
    },
    "macos-app": {
        "prefix": "",
        "executables": [
            "MacOS/my-pdf-utils",
            "MacOS/mpdfu",
            "MacOS/mpdfu-printer",
            "Resources/ocr/tesseract",
            "Resources/print/cups/install.sh",
            "Resources/print/cups/uninstall.sh",
        ],
        "required": [
            "Info.plist",
            "MacOS/my-pdf-utils",
            "MacOS/mpdfu",
            "MacOS/mpdfu-printer",
            "Resources/ocr/tesseract",
            "Resources/ocr/tessdata/eng.traineddata",
            "Resources/ocr/tessdata/osd.traineddata",
            "Resources/ocr/tessdata/configs/tsv",
            "Resources/ocr/helper-manifest.json",
            "Resources/print/cups/install.sh",
            "Resources/print/cups/uninstall.sh",
            "Resources/print/cups/mpdfu.ppd",
        ],
    },
    "linux-prefix": {
        "prefix": "",
        "executables": [
            "usr/bin/mpdfu",
            "usr/bin/my-pdf-utils",
            "usr/lib/my-pdf-utils/bin/mpdfu",
            "usr/lib/my-pdf-utils/bin/my-pdf-utils",
            "usr/lib/my-pdf-utils/bin/mpdfu-printer",
            "usr/lib/my-pdf-utils/bin/bsdtar",
            "usr/lib/my-pdf-utils/ocr/tesseract",
            "usr/share/my-pdf-utils/print/cups/install.sh",
        ],
        "required": [
            "usr/bin/mpdfu",
            "usr/bin/my-pdf-utils",
            "usr/lib/my-pdf-utils/bin/mpdfu",
            "usr/lib/my-pdf-utils/bin/my-pdf-utils",
            "usr/lib/my-pdf-utils/bin/mpdfu-printer",
            "usr/lib/my-pdf-utils/bin/bsdtar",
            "usr/lib/my-pdf-utils/ocr/tesseract",
            "usr/lib/my-pdf-utils/ocr/tessdata/eng.traineddata",
            "usr/lib/my-pdf-utils/ocr/tessdata/osd.traineddata",
            "usr/lib/my-pdf-utils/ocr/tessdata/configs/tsv",
            "usr/lib/my-pdf-utils/ocr/helper-manifest.json",
            "usr/share/applications/my-pdf-utils.desktop",
            "usr/share/icons/hicolor/scalable/apps/my-pdf-utils.svg",
            "usr/share/my-pdf-utils/print/cups/install.sh",
        ],
    },
    "linux-appdir": {
        "prefix": "",
        "executables": ["AppRun", "usr/lib/my-pdf-utils/bin/bsdtar"],
        "required": [
            "AppRun",
            "my-pdf-utils.desktop",
            "my-pdf-utils.svg",
            "usr/bin/mpdfu",
            "usr/bin/my-pdf-utils",
            "usr/lib/my-pdf-utils/bin/mpdfu",
            "usr/lib/my-pdf-utils/bin/my-pdf-utils",
            "usr/lib/my-pdf-utils/bin/mpdfu-printer",
            "usr/lib/my-pdf-utils/bin/bsdtar",
            "usr/lib/my-pdf-utils/ocr/tesseract",
            "usr/lib/my-pdf-utils/ocr/tessdata/eng.traineddata",
            "usr/lib/my-pdf-utils/ocr/tessdata/osd.traineddata",
            "usr/lib/my-pdf-utils/ocr/tessdata/configs/tsv",
            "usr/lib/my-pdf-utils/ocr/helper-manifest.json",
            "usr/share/my-pdf-utils/print/cups/install.sh",
        ],
    },
}

DOC_PREFIXES = {
    "windows": "",
    "macos-app": "Resources/",
    "linux-prefix": "usr/share/doc/my-pdf-utils/",
    "linux-appdir": "usr/share/doc/my-pdf-utils/",
}

FORBIDDEN_TOKENS = (
    "Invoke-WebRequest",
    "Invoke-RestMethod",
    "Start-BitsTransfer",
    "self_update",
    "update-informer",
    "auto-updater",
    "auto updater",
)
SHELL_FORBIDDEN = ("curl ", "curl.exe", "wget ", "wget.exe")
SCRIPT_SUFFIXES = {".sh", ".ps1", ".cmd", ".bat", ".desktop", ".ppd"}
LINK_RE = re.compile(r"\]\(([^)\s]+(?:\s+\"[^\"]*\")?)\)")
IGNORED_LINK_PREFIXES = ("http://", "https://", "mailto:", "data:", "#")


def check_doc_links(root: pathlib.Path, doc_prefix: str) -> list[str]:
    """Every relative link in the shipped docs must resolve inside the package."""
    broken: list[str] = []
    docs = root / doc_prefix / "docs"
    for markdown in sorted(docs.glob("*.md")):
        text = markdown.read_text(encoding="utf-8", errors="replace")
        for match in LINK_RE.finditer(text):
            target = match.group(1).strip()
            if target.startswith("<") and ">" in target:
                target = target[1 : target.index(">")]
            else:
                target = target.split()[0]
            if not target or target.startswith(IGNORED_LINK_PREFIXES):
                continue
            plain = target.split("#", 1)[0].split("?", 1)[0]
            if not plain:
                continue
            if not (markdown.parent / plain).resolve().exists():
                broken.append(f"{markdown.relative_to(root).as_posix()} -> {target}")
    return broken


def executable(path: pathlib.Path) -> bool:
    if sys.platform == "win32":
        return True
    return bool(path.stat().st_mode & (stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH))


def scan_scripts(root: pathlib.Path) -> list[str]:
    findings: list[str] = []
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        name = path.name
        is_wrapper = name in {"AppRun", "mpdfu", "my-pdf-utils"} and path.suffix == ""
        if path.suffix.lower() not in SCRIPT_SUFFIXES and not is_wrapper:
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for number, line in enumerate(text.splitlines(), start=1):
            lowered = line.lower()
            for token in FORBIDDEN_TOKENS:
                if token.lower() in lowered:
                    findings.append(f"{path.relative_to(root)}:{number}: {token}")
            for token in SHELL_FORBIDDEN:
                if token in lowered and not lowered.lstrip().startswith("#"):
                    findings.append(f"{path.relative_to(root)}:{number}: {token.strip()}")
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--layout", required=True, choices=sorted(LAYOUTS))
    parser.add_argument("--root", required=True)
    parser.add_argument("--version", default=None, help="expected package version")
    parser.add_argument("--report-json", default=None)
    args = parser.parse_args(argv)

    root = pathlib.Path(args.root)
    layout = LAYOUTS[args.layout]
    prefix = layout["prefix"]
    doc_prefix = DOC_PREFIXES[args.layout]
    failures: list[str] = []
    passes: list[str] = []

    if not root.is_dir():
        print(f"FAIL root: {root} is not a directory")
        return 1

    def check(condition: bool, label: str, detail: str = "") -> None:
        if condition:
            passes.append(label)
        else:
            failures.append(f"{label}: {detail}" if detail else label)

    required = [
        *layout["required"],
        *[f"{doc_prefix}{doc}" for doc in COMMON_DOCS],
        *[f"{doc_prefix}{lic}" for lic in COMMON_LICENSES],
        *[f"{doc_prefix}{item}" for item in COMMON_SBOM],
        *[f"{doc_prefix}{item}" for item in COMMON_ROOT],
    ]
    missing = [item for item in required if not (root / item).is_file()]
    check(not missing, "required files", f"missing {missing}")
    empty = [
        item
        for item in required
        if (root / item).is_file() and (root / item).stat().st_size == 0
    ]
    check(not empty, "required files non-empty", f"empty {empty}")

    bad_exec = [item for item in layout["executables"] if (root / item).is_file() and not executable(root / item)]
    check(not bad_exec, "executable bits", f"not executable: {bad_exec}")

    helper = next(
        (root / item for item in required if item.endswith("tesseract") or item.endswith("tesseract.exe")),
        None,
    )
    # The Windows helper is a self-contained executable; on macOS/Linux the
    # tesseract launcher is small and loads bundled libtesseract et al.
    helper_minimum = 1_000_000 if args.layout == "windows" else 10_000
    check(
        helper is not None and helper.is_file() and helper.stat().st_size > helper_minimum,
        "OCR helper size",
        str(helper),
    )

    eng = next((root / item for item in required if item.endswith("eng.traineddata")), None)
    check(eng is not None and eng.is_file() and eng.stat().st_size > 100_000, "English OCR data size", str(eng))
    osd = next((root / item for item in required if item.endswith("osd.traineddata")), None)
    check(osd is not None and osd.is_file() and osd.stat().st_size > 100_000, "orientation OCR data size", str(osd))

    sbom = root / doc_prefix / "sbom" / "spdx-inventory.json"
    try:
        inventory = json.loads(sbom.read_text(encoding="utf-8"))
        packages = inventory.get("packages", [])
        check(bool(packages), "SBOM packages", "inventory has no packages")
        check(
            any(pkg.get("workspaceMember") for pkg in packages),
            "SBOM workspace packages",
            "no workspace member recorded",
        )
    except (OSError, json.JSONDecodeError) as exc:
        check(False, "SBOM parses", str(exc))

    notices = root / doc_prefix / "licenses" / "THIRD-PARTY-NOTICES.md"
    if notices.is_file():
        text = notices.read_text(encoding="utf-8", errors="replace")
        check("Tesseract" in text, "notices mention bundled OCR helper")
        check("tessdata_fast" in text, "notices mention bundled OCR data")
        check("Rust dependencies" in text, "notices list Rust dependencies")

    version_file = root / doc_prefix / "VERSION.txt"
    if version_file.is_file() and args.version:
        recorded = version_file.read_text(encoding="utf-8").strip()
        check(
            recorded.startswith(args.version),
            "VERSION.txt matches",
            f"expected {args.version}, got {recorded!r}",
        )

    build_info = root / doc_prefix / "build-info.json"
    if build_info.is_file():
        try:
            info = json.loads(build_info.read_text(encoding="utf-8"))
            check(bool(info.get("commit")), "build-info commit recorded")
            check(bool(info.get("version")), "build-info version recorded")
        except json.JSONDecodeError as exc:
            check(False, "build-info parses", str(exc))

    findings = scan_scripts(root)
    check(not findings, "no network/updater commands in shipped scripts", "; ".join(findings))

    broken_links = check_doc_links(root, doc_prefix)
    check(
        not broken_links,
        "documentation links resolve offline",
        f"{len(broken_links)} broken: {'; '.join(broken_links[:10])}",
    )

    files = [path for path in root.rglob("*") if path.is_file()]
    total = sum(path.stat().st_size for path in files)
    print(f"layout {args.layout}: {len(files)} files, {total / (1024 * 1024):.1f} MiB under {root}")
    for label in passes:
        print(f"PASS {label}")
    for failure in failures:
        print(f"FAIL {failure}")

    report = {
        "layout": args.layout,
        "root": str(root),
        "files": len(files),
        "bytes": total,
        "passes": passes,
        "failures": failures,
        "ok": not failures,
    }
    if args.report_json:
        path = pathlib.Path(args.report_json)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"{len(passes)} pass, {len(failures)} fail")
    return 0 if not failures else 1


if __name__ == "__main__":
    raise SystemExit(main())
