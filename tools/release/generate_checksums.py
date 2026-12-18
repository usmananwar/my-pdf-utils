#!/usr/bin/env python3
"""Generate sorted SHA-256 checksums for release artifacts.

Usage (from the repository root, build time only):

    python tools/release/generate_checksums.py --dir dist --out dist/SHA256SUMS

Every regular file in ``--dir`` (recursively, excluding the output files) is
hashed, sorted by relative path, and written as ``<sha256>  <relative path>``
lines compatible with ``sha256sum -c``. A sibling ``checksums.json`` records
sizes and hashes for the release notes and SBOM attestation.

Requires Python 3.11+ and the standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dir", required=True, help="directory containing release artifacts")
    parser.add_argument("--out", default=None, help="checksum file (default: <dir>/SHA256SUMS)")
    parser.add_argument("--json-out", default=None)
    args = parser.parse_args(argv)

    root = pathlib.Path(args.dir)
    out = pathlib.Path(args.out) if args.out else root / "SHA256SUMS"
    json_out = pathlib.Path(args.json_out) if args.json_out else out.with_suffix(".json")
    excluded = {out.resolve(), json_out.resolve()}
    entries = []
    for path in sorted(root.rglob("*")):
        if not path.is_file() or path.resolve() in excluded:
            continue
        entries.append(
            {
                "path": path.relative_to(root).as_posix(),
                "size": path.stat().st_size,
                "sha256": sha256_file(path),
            }
        )
    lines = [f"{entry['sha256']}  {entry['path']}" for entry in entries]
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(lines) + ("\n" if lines else ""), encoding="utf-8")
    json_out.write_text(json.dumps(entries, indent=2) + "\n", encoding="utf-8")
    print(f"{len(entries)} artifacts -> {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
