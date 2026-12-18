#!/usr/bin/env python3
"""Render release notes from the packaging template.

Usage (from the repository root, build time only):

    python tools/release/make_release_notes.py --version 0.1.0 --tag v0.1.0 \
        --commit <sha> --checksums dist/SHA256SUMS --sbom dist/sbom/spdx-inventory.json \
        --out dist/RELEASE-NOTES.md

Placeholders in ``packaging/release-notes-template.md``:

    {{VERSION}} {{TAG}} {{COMMIT}} {{SHORT_COMMIT}} {{DATE}}
    {{CHECKSUMS}} {{SBOM_SUMMARY}}

``--date`` (or ``SOURCE_DATE_EPOCH``) fixes the date for reproducible output;
otherwise the current UTC date is used. Requires Python 3.11+ and the
standard library only.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import pathlib

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_TEMPLATE = REPO_ROOT / "packaging" / "release-notes-template.md"


def resolve_date(explicit: str | None) -> str:
    if explicit:
        return explicit
    epoch = os.environ.get("SOURCE_DATE_EPOCH")
    if epoch and epoch.isdigit():
        return datetime.datetime.fromtimestamp(
            int(epoch), tz=datetime.timezone.utc
        ).strftime("%Y-%m-%d")
    return datetime.datetime.now(tz=datetime.timezone.utc).strftime("%Y-%m-%d")


def sbom_summary(path: pathlib.Path | None) -> str:
    if path is None or not path.is_file():
        return "SBOM: not attached to this run."
    data = json.loads(path.read_text(encoding="utf-8"))
    packages = data.get("packages", [])
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    workspace = sum(1 for pkg in packages if pkg.get("workspaceMember"))
    return (
        f"SBOM: SPDX-2.3 inventory with {len(packages)} packages "
        f"({workspace} workspace members), sha256 `{digest}`."
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--checksums", default=None)
    parser.add_argument("--sbom", default=None)
    parser.add_argument("--template", default=str(DEFAULT_TEMPLATE))
    parser.add_argument("--date", default=None)
    parser.add_argument("--out", required=True)
    args = parser.parse_args(argv)

    template = pathlib.Path(args.template).read_text(encoding="utf-8")
    checksums = (
        pathlib.Path(args.checksums).read_text(encoding="utf-8").strip()
        if args.checksums and pathlib.Path(args.checksums).is_file()
        else "No artifacts were attached to this run."
    )
    values = {
        "{{VERSION}}": args.version,
        "{{TAG}}": args.tag,
        "{{COMMIT}}": args.commit,
        "{{SHORT_COMMIT}}": args.commit[:12],
        "{{DATE}}": resolve_date(args.date),
        "{{CHECKSUMS}}": checksums,
        "{{SBOM_SUMMARY}}": sbom_summary(
            pathlib.Path(args.sbom) if args.sbom else None
        ),
    }
    text = template
    for key, value in values.items():
        text = text.replace(key, value)
    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding="utf-8")
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
