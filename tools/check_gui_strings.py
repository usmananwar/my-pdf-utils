#!/usr/bin/env python3
"""Flag hardcoded user-visible strings in the GUI UI layer.

Usage:
    python tools/check_gui_strings.py [--root crates/mpdfu-gui/src]

Every shell string must come from the resource bundle (src/i18n/en.json) via
a TextId constant. This lint is a cheap safety net next to the bundle
completeness test: it scans non-test Rust source under the GUI crate for
double-quoted literals that look like sentences (contain a space and at least
two ASCII letters) and reports them.

Exemptions:
  * files under src/i18n/ (the bundle itself),
  * everything from the first `#[cfg(test)]` line to the end of a file,
  * any line containing the marker `i18n-exempt` (with a reason in review).

Exits 0 when clean, 1 with a list of offenders otherwise.
Requires Python 3.10+; paths are relative to the repository root.
"""

import argparse
import pathlib
import re
import sys

STRING_LITERAL = re.compile(r'"((?:[^"\\]|\\.)*)"')
PLACEHOLDER = re.compile(r"\{[^{}]*\}")
SKIP_DIRS = {"i18n"}


def looks_like_sentence(value: str) -> bool:
    """True for literals that read like UI copy rather than ids/paths."""
    if " " not in value:
        return False
    # Placeholders are data, not words: "{} {unit_name}" is a template.
    plain = PLACEHOLDER.sub("", value)
    if " " not in plain:
        return False
    letters = sum(1 for ch in plain if ch.isascii() and ch.isalpha())
    if letters < 2:
        return False
    words = [word for word in plain.split() if any(ch.isalpha() for ch in word)]
    return bool(words)


def check_file(path: pathlib.Path) -> list[tuple[int, str]]:
    offenders: list[tuple[int, str]] = []
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        return offenders
    # A marker exempts the statement it annotates; multi-line `format!`
    # calls keep the marker on a preceding line, so carry it forward a few.
    exempt_lines = 0
    for number, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if stripped.startswith("#[cfg(test)]"):
            break
        if "i18n-exempt" in line:
            exempt_lines = 5
        if exempt_lines > 0:
            exempt_lines -= 1
            continue
        if stripped.startswith("//"):
            continue
        for match in STRING_LITERAL.finditer(line):
            if looks_like_sentence(match.group(1)):
                offenders.append((number, match.group(1)))
    return offenders


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        default="crates/mpdfu-gui/src",
        help="GUI source root to scan (default: crates/mpdfu-gui/src)",
    )
    args = parser.parse_args()
    root = pathlib.Path(args.root)
    if not root.is_dir():
        print(f"error: not a directory: {root}", file=sys.stderr)
        return 1

    checked = 0
    failures = 0
    for path in sorted(root.rglob("*.rs")):
        relative = path.relative_to(root)
        if relative.parts and relative.parts[0] in SKIP_DIRS:
            continue
        checked += 1
        for number, value in check_file(path):
            failures += 1
            print(f"{path}:{number}: hardcoded UI string: {value!r}")
    if failures:
        print(
            f"error: {failures} hardcoded UI string(s) found; "
            "move them into src/i18n/en.json and reference a TextId",
            file=sys.stderr,
        )
        return 1
    print(f"GUI string check ok: {checked} file(s), no hardcoded UI strings")
    return 0


if __name__ == "__main__":
    sys.exit(main())
