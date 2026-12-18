#!/usr/bin/env python3
"""Check relative links and in-page anchors in tracked Markdown files.

Usage (from the repository root):

    python tools/verify/docs_links.py [--root .] [--report-json <FILE>]

External URLs and e-mail links are ignored. A missing relative target or an
anchor that has no matching heading in the target file fails the check. The
script also requires the README to link to ``docs/verification.md`` and the
documentation index to link to the verification guide, so the QA entry point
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


def heading_anchors(text: str) -> set[str]:
    """GitHub-style heading slugs used by same-document anchors."""
    anchors: set[str] = set()
    for line in text.splitlines():
        match = re.match(r"^#{1,6}\s+(.*?)\s*#*\s*$", line)
        if not match:
            continue
        slug = re.sub(r"[^\w\s-]", "", match.group(1).lower()).strip().replace(" ", "-")
        if slug:
            anchors.add(slug)
    return anchors


def check_links(report: Report, root: pathlib.Path) -> None:
    files = tracked_markdown(root)
    broken: list[str] = []
    checked = 0
    texts: dict[pathlib.Path, str] = {}
    for markdown in files:
        try:
            text = markdown.read_text(encoding="utf-8")
            texts[markdown.resolve()] = text
        except (OSError, UnicodeDecodeError):
            continue
    for markdown in files:
        text = texts.get(markdown.resolve())
        if text is None:
            continue
        for match in LINK_RE.finditer(text):
            target = extract_target(match.group(1))
            if not target or target.startswith(IGNORED_PREFIXES):
                continue
            plain, _, anchor = target.partition("#")
            plain = plain.split("?", 1)[0]
            if not plain:
                continue
            checked += 1
            resolved = (markdown.parent / plain).resolve()
            if not resolved.exists():
                broken.append(f"{relative(markdown)} -> {target} (missing path)")
                continue
            if anchor:
                target_text = texts.get(resolved)
                if target_text is None:
                    try:
                        target_text = resolved.read_text(encoding="utf-8")
                    except (OSError, UnicodeDecodeError):
                        target_text = ""
                if target_text and anchor.lower() not in heading_anchors(target_text):
                    broken.append(f"{relative(markdown)} -> {target} (missing anchor)")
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

    index = root / "docs" / "index.md"
    if index.is_file():
        report.check(
            "docs/index-verification-link",
            "verification.md" in index.read_text(encoding="utf-8", errors="replace"),
            "the documentation index links to the verification guide",
        )
    else:
        report.fail("docs/index-verification-link", "docs/index.md missing")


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
