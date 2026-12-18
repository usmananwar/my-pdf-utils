#!/usr/bin/env python3
"""Fetch and verify the build-time OCR assets bundled by the installers.

Usage (from the repository root, build time only):

    python tools/release/fetch_ocr_assets.py --platform windows --dest build/ocr
    python tools/release/fetch_ocr_assets.py --platform linux --dest build/ocr

Downloads the pinned English and orientation data (``tessdata_fast``) and,
on Windows, the pinned Tesseract installer, verifies every SHA-256 against
``packaging/pins.json``, and stages only the files the product needs:

  * ``tessdata/eng.traineddata`` and ``tessdata/osd.traineddata``
  * ``tessdata/configs/tsv`` (the TSV output config the OCR pipeline uses)
  * Windows: ``tesseract.exe``, its runtime DLLs, and the remaining small
    Tesseract config files from the unpacked installer.

This script is a build tool. It is never shipped and no installer or
product code calls it; installs stay fully offline. It writes a
``helper-manifest.json`` with the staged file hashes so the package content
audit can verify what was bundled.

Requires Python 3.11+ and the standard library only (plus 7-Zip on Windows).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import urllib.request

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_PINS = REPO_ROOT / "packaging" / "pins.json"
TSV_CONFIG = REPO_ROOT / "packaging" / "ocr" / "configs" / "tsv"
USER_AGENT = "my-pdf-utils-packaging/0.1 (+https://github.com/usmananwar/my-pdf-utils)"


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url: str, dest: pathlib.Path) -> None:
    """Download ``url`` to ``dest`` unless an identical cached copy exists."""
    if dest.is_file():
        return
    dest.parent.mkdir(parents=True, exist_ok=True)
    print(f"fetch {url}")
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=120) as response:  # noqa: S310 - fixed https pins
        with dest.open("wb") as handle:
            shutil.copyfileobj(response, handle)


def verified_download(url: str, expected: str, dest: pathlib.Path) -> pathlib.Path:
    download(url, dest)
    actual = sha256_file(dest)
    if actual.lower() != expected.lower():
        dest.unlink(missing_ok=True)
        raise SystemExit(
            f"checksum mismatch for {url}\n  expected {expected}\n  actual   {actual}"
        )
    print(f"ok     {dest.name} sha256 {actual}")
    return dest


def find_seven_zip(explicit: str | None) -> pathlib.Path:
    candidates = []
    if explicit:
        candidates.append(pathlib.Path(explicit))
    candidates.append(pathlib.Path(r"C:\Program Files\7-Zip\7z.exe"))
    found = shutil.which("7z") or shutil.which("7za")
    if found:
        candidates.append(pathlib.Path(found))
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise SystemExit("7-Zip not found; pass --seven-zip or install 7-Zip")


def stage_windows_helper(
    pins: dict, dest: pathlib.Path, cache: pathlib.Path, seven_zip: pathlib.Path
) -> dict:
    spec = pins["tesseract"]["windows"]
    installer = verified_download(spec["url"], spec["sha256"], cache / "tesseract-win-setup.exe")
    paths: dict[str, str] = {}
    with tempfile.TemporaryDirectory(prefix="mpdfu-tesseract-") as temp:
        unpacked = pathlib.Path(temp) / "unpacked"
        subprocess.run(  # fixed argv; build-time tool
            [str(seven_zip), "x", str(installer), f"-o{unpacked}", "-y"],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        helper = unpacked / "tesseract.exe"
        if not helper.is_file():
            raise SystemExit("unpacked Tesseract installer has no tesseract.exe")
        shutil.copy2(helper, dest / "tesseract.exe")
        for dll in sorted(unpacked.glob("*.dll")):
            shutil.copy2(dll, dest / dll.name)
        configs = dest / "tessdata" / "configs"
        configs.mkdir(parents=True, exist_ok=True)
        for source in sorted((unpacked / "tessdata" / "configs").glob("*")):
            if source.is_file():
                shutil.copy2(source, configs / source.name)
        tessconfigs = unpacked / "tessdata" / "tessconfigs"
        if tessconfigs.is_dir():
            shutil.copytree(tessconfigs, dest / "tessdata" / "tessconfigs", dirs_exist_ok=True)
        pdf_ttf = unpacked / "tessdata" / "pdf.ttf"
        if pdf_ttf.is_file():
            shutil.copy2(pdf_ttf, dest / "tessdata" / "pdf.ttf")
        for name in ["tesseract.exe", *sorted(p.name for p in unpacked.glob("*.dll"))]:
            paths[name] = sha256_file(dest / name)
    return {
        "version": pins["tesseract"]["version"],
        "license": pins["tesseract"]["license"],
        "source": spec["url"],
        "sourceSha256": spec["sha256"],
        "files": paths,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", required=True, choices=["windows", "macos", "linux"])
    parser.add_argument("--dest", required=True, help="staging directory for OCR assets")
    parser.add_argument("--pins", default=str(DEFAULT_PINS))
    parser.add_argument("--cache", default=None, help="download cache (default: temp dir)")
    parser.add_argument("--seven-zip", default=None)
    args = parser.parse_args(argv)

    pins = json.loads(pathlib.Path(args.pins).read_text(encoding="utf-8"))
    dest = pathlib.Path(args.dest)
    dest.mkdir(parents=True, exist_ok=True)
    cache = (
        pathlib.Path(args.cache)
        if args.cache
        else pathlib.Path(tempfile.gettempdir()) / "mpdfu-packaging-cache"
    )
    cache.mkdir(parents=True, exist_ok=True)

    tessdata = dest / "tessdata"
    tessdata.mkdir(parents=True, exist_ok=True)
    staged: dict[str, str] = {}
    for name, spec in pins["tessdata"]["files"].items():
        verified_download(spec["url"], spec["sha256"], cache / name)
        shutil.copy2(cache / name, tessdata / name)
        staged[f"tessdata/{name}"] = sha256_file(tessdata / name)
    configs = tessdata / "configs"
    configs.mkdir(parents=True, exist_ok=True)
    shutil.copy2(TSV_CONFIG, configs / "tsv")
    staged["tessdata/configs/tsv"] = sha256_file(configs / "tsv")

    manifest: dict = {
        "platform": args.platform,
        "tessdata": {
            "project": pins["tessdata"]["project"],
            "release": pins["tessdata"]["release"],
            "license": pins["tessdata"]["license"],
            "files": {
                name: {
                    "url": spec["url"],
                    "sha256": spec["sha256"],
                }
                for name, spec in pins["tessdata"]["files"].items()
            },
        },
        "files": staged,
    }
    if args.platform == "windows":
        helper = stage_windows_helper(pins, dest, cache, find_seven_zip(args.seven_zip))
        manifest["tesseract"] = helper
        for name, digest in helper["files"].items():
            manifest["files"][name] = digest

    manifest_path = dest / "helper-manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"wrote {manifest_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
