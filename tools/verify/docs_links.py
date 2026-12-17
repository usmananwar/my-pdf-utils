#!/usr/bin/env python3
"""Check relative links in tracked Markdown files resolve to real paths.

Usage (from the repository root):

    python tools/verify/docs_links.py [--root .] [--report-json <FILE>]

External URLs, e-mail links, pure anchors and generated/scratch directories
are ignored. A missing relative target fails the check. The script also
requires the README to link to ``docs/verification.md`` so the QA entry point
is discoverable.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
from typing import Any

from verify_common import REPO_ROOT, Report, relative

LINK_RE = re.compile(r"\]\(([^)\s]+(?:\s+\"[^\"]*\")?)\)")
IGNORED_PREFIXES = ("http://", "https://", "mailto:", "data:", "#")


def tracked_markdown(root: pathlib.Path) -> list[pathlib.Path]:
    try:
        proc = subprocess.run(
            ["git", "ls-files", "*.md"],
            cwd=str(root),
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            return [root / line for line in proc.stdout.splitlines() if line.strip()]
    except OSError:
        pass
    return sorted(root.rglob("*.md"))


def extract_target(raw: str) -> str:
    target = raw.strip()
    if target.startswith("<") and ">" in target:
        target = target[1 : target.index(">")]
    else:
        target = target.split()[0]
    return target


def check_links(report: Report, root: pathlib.Path) -> None:
    files = tracked_markdown(root)
    broken: list[str] = []
    checked = 0
    for markdown in files:
        try:
            text = markdown.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        for match in LINK_RE.finditer(text):
            target = extract_target(match.group(1))
            if not target or target.startswith(IGNORED_PREFIXES):
                continue
            plain = target.split("#", 1)[0].split("?", 1)[0]
            if not plain:
                continue
            checked += 1
            resolved = (markdown.parent / plain).resolve()
            if not resolved.exists():
                broken.append(f"{relative(markdown)} -> {target}")
    report.check(
        "docs/relative-links",
        not broken,
        f"{checked} relative links in {len(files)} Markdown files"
        + (f"; broken: {broken}" if broken else ""),
        broken=broken,
    )

    readme = root / "README.md"
    if readme.is_file():
        text = readme.read_text(encoding="utf-8")
        report.check(
            "docs/verification-link",
            "docs/verification.md" in text,
            "README links to the verification guide",
        )
    else:
        report.fail("docs/verification-link", "README.md missing")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", default=str(REPO_ROOT))
    parser.add_argument("--report-json", default=None)
    args = parser.parse_args(argv)
    report = Report("docs link check")
    check_links(report, pathlib.Path(args.root).resolve())
    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
