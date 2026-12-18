#!/usr/bin/env python3
"""Generate the third-party notices bundle for a release package.

Usage (from the repository root, build time only):

    python tools/release/make_notices.py --out build/licenses/THIRD-PARTY-NOTICES.md \
        [--commit <sha>] [--version <version>] [--ocr-notice packaging/notices/OCR-NOTICE.md]

Runs ``cargo metadata --locked`` and, for every non-workspace package, reads
the license/notice files that Cargo already unpacked in the local registry
source directory. Identical texts are grouped, so the output stays compact
and deterministic. Packages without a license file in their source archive
are listed with their declared license expression and a crates.io pointer
instead of invented text.

This script is a build tool: it is never shipped and performs no network
access (the OCR notice is read from the repository).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import subprocess
from typing import Any

LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def metadata() -> dict[str, Any]:
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--offline"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(f"cargo metadata failed: {proc.stderr.strip()[:400]}")
    return json.loads(proc.stdout)


def license_files(package: dict[str, Any]) -> list[pathlib.Path]:
    root = pathlib.Path(package["manifest_path"]).parent
    files: list[pathlib.Path] = []
    declared = package.get("license_file")
    if declared:
        candidate = root / declared
        if candidate.is_file():
            files.append(candidate)
    for entry in sorted(root.iterdir()):
        name = entry.name.lower()
        if entry.is_file() and name.startswith(LICENSE_PREFIXES):
            if entry not in files:
                files.append(entry)
    return files


def collect(meta: dict[str, Any]) -> tuple[dict[str, dict], list[dict]]:
    members = set(meta.get("workspace_members", []))
    groups: dict[str, dict] = {}
    missing: list[dict] = []
    for package in meta.get("packages", []):
        if package["id"] in members:
            continue
        name = package["name"]
        version = package["version"]
        expression = package.get("license") or "UNKNOWN"
        files = license_files(package)
        if not files:
            missing.append(
                {
                    "name": name,
                    "version": version,
                    "license": expression,
                    "repository": package.get("repository") or "",
                }
            )
            continue
        for path in files:
            data = path.read_bytes()
            digest = sha256_bytes(data)
            group = groups.setdefault(
                digest,
                {
                    "sha256": digest,
                    "text": data.decode("utf-8", "replace").strip(),
                    "packages": [],
                },
            )
            group["packages"].append(
                {
                    "name": name,
                    "version": version,
                    "license": expression,
                    "file": path.name,
                }
            )
    for group in groups.values():
        group["packages"].sort(key=lambda item: (item["name"], item["version"]))
    return groups, sorted(missing, key=lambda item: (item["name"], item["version"]))


def render(
    groups: dict[str, dict],
    missing: list[dict],
    version: str,
    commit: str,
    ocr_notice: pathlib.Path | None,
) -> str:
    lines = [
        "# Third-party notices",
        "",
        f"my-pdf-utils {version} (commit `{commit}`)",
        "",
        "This package is licensed under MIT OR Apache-2.0; see `LICENSE-MIT` and",
        "`LICENSE-APACHE`. It bundles or links the third-party components listed",
        "below. Each component remains under its own license and copyright.",
        "",
    ]
    if ocr_notice and ocr_notice.is_file():
        lines.extend(
            [
                "## Bundled OCR helper and language data",
                "",
                ocr_notice.read_text(encoding="utf-8").strip(),
                "",
            ]
        )
    lines.extend(
        [
            "## Rust dependencies with shipped license texts",
            "",
            f"{len(groups)} unique license/notice texts cover the dependencies below.",
            "",
        ]
    )
    for index, group in enumerate(
        sorted(groups.values(), key=lambda item: item["sha256"]), start=1
    ):
        lines.append(f"### Notice {index} (sha256 {group['sha256'][:16]}…)")
        lines.append("")
        lines.append(
            "Used by: "
            + ", ".join(
                f"`{item['name']} {item['version']}` ({item['license']})"
                for item in group["packages"]
            )
        )
        lines.append("")
        lines.append("```text")
        lines.append(group["text"])
        lines.append("```")
        lines.append("")
    if missing:
        lines.extend(
            [
                "## Dependencies without a license file in the source archive",
                "",
                "The declared license expression is recorded; the upstream",
                "crate page carries the authoritative text.",
                "",
                "| Package | Declared license | Upstream |",
                "| --- | --- | --- |",
            ]
        )
        for item in missing:
            upstream = item["repository"] or f"https://crates.io/crates/{item['name']}/{item['version']}"
            lines.append(f"| `{item['name']} {item['version']}` | {item['license']} | {upstream} |")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True)
    parser.add_argument("--version", default="0.1.0")
    parser.add_argument("--commit", default="unknown")
    parser.add_argument("--ocr-notice", default=None)
    parser.add_argument("--manifest-out", default=None)
    args = parser.parse_args(argv)

    groups, missing = collect(metadata())
    ocr_notice = pathlib.Path(args.ocr_notice) if args.ocr_notice else None
    text = render(groups, missing, args.version, args.commit, ocr_notice)
    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding="utf-8")
    manifest = {
        "version": args.version,
        "commit": args.commit,
        "licenseTextGroups": len(groups),
        "packagesCovered": sum(len(group["packages"]) for group in groups.values()),
        "packagesWithoutLicenseFile": len(missing),
        "outputSha256": sha256_bytes(text.encode("utf-8")),
    }
    manifest_path = (
        pathlib.Path(args.manifest_out) if args.manifest_out else out.with_suffix(".json")
    )
    manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {out} ({manifest['licenseTextGroups']} license texts, "
          f"{manifest['packagesCovered']} packages, {len(missing)} without a license file)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
