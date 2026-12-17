#!/usr/bin/env python3
"""Reusable redaction deep-scan harness.

Builds a sentinel PDF locally, runs the real ``mpdfu redact`` CLI, and scans
the output as raw bytes, as object bodies, as decompressed streams, and as
extracted literal text. Sentinels inside the targeted rectangle must be
gone from *every* view; a sentinel on the untouched page must remain.

Usage (from the repository root):

    python tools/verify/redaction/redaction_scan.py --out <DIR> \
        [--cli <PATH>] [--sentinel <TOKEN>] [--build]

``--out`` is required and should be a disposable directory. ``--cli``
defaults to ``target/debug/mpdfu``; ``--build`` runs ``cargo build -q -p
mpdfu-cli`` when that binary is missing. Python 3.11+, standard library
only. No network, no third-party PDF product, no committed fixtures.

Sentinels inside the targeted rectangle and in globally scrubbed structures
must be absent from every view. A separate sentinel on the same page outside
the rectangle is expected to stay searchable, and the second page is
expected to keep its own text.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys
import zlib
from typing import Any

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from fixtures import Pdf, esc, stream_obj  # noqa: E402

DEFAULT_SENTINEL = "ZERO_LEAK_7F3A9C2E"
OUTSIDE_SENTINEL = "KEEP_OUTSIDE_4B1D92"
VISIBLE_OUTSIDE_SENTINEL = "VISIBLE-KEEP-91A7"
RECT = (1, 80, 660, 460, 100)  # page, x, y, width, height in PDF points


def build_fixture(inside: str, outside: str) -> bytes:
    """Assemble a small PDF with sentinels in every relevant structure."""
    pdf = Pdf("1.7")
    info_id = pdf.new(
        b"<< /Title (Fixture) /CustomSecret (" + esc(inside) + b") >>"
    )
    font_id = pdf.new(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")
    pages_id = pdf.new()

    # Image-only page content whose uncompressed stream contains the token.
    image_data = (inside * 64).encode("utf-8")[:768].ljust(768, b"\x00")
    image_id = pdf.new(
        b"<< /Type /XObject /Subtype /Image /Width 16 /Height 16 "
        b"/ColorSpace /DeviceRGB /BitsPerComponent 8 >>\n"
        + stream_obj(image_data)
    )
    ocg_id = pdf.new(b"<< /Type /OCG /Name (" + esc(inside) + b") >>")
    oc_id = pdf.new(
        b"<< /OCGs [" + str(ocg_id).encode() + b" 0 R] "
        b"/D << /Hidden [" + str(ocg_id).encode() + b" 0 R] >> >>"
    )

    page1_text = (
        b"BT /F1 18 Tf 100 700 Td (" + esc(inside) + b") Tj ET\n"
        b"/OC /Rm0 BDC\n"
        b"BT /F1 12 Tf 100 650 Td (" + esc(inside) + b") Tj ET\n"
        b"EMC\n"
        b"BT /F1 14 Tf 100 300 Td (" + esc(VISIBLE_OUTSIDE_SENTINEL) + b") Tj ET\n"
        b"q 100 0 0 100 100 100 cm /Im1 Do Q\n"
    )
    page2_text = b"BT /F1 18 Tf 100 700 Td (" + esc(outside) + b") Tj ET\n"
    page1_content = pdf.new(stream_obj(page1_text))
    page2_content = pdf.new(stream_obj(page2_text))
    annot_id = pdf.new(
        b"<< /Type /Annot /Subtype /Text /Rect [120 600 160 640] "
        b"/Contents (" + esc(inside) + b") >>"
    )
    resources1 = pdf.new(
        b"<< /Font << /F1 " + str(font_id).encode() + b" 0 R >> "
        b"/XObject << /Im1 " + str(image_id).encode() + b" 0 R >> "
        b"/Properties << /Rm0 " + str(ocg_id).encode() + b" 0 R >> >>"
    )
    resources2 = pdf.new(
        b"<< /Font << /F1 " + str(font_id).encode() + b" 0 R >> >>"
    )
    page1_id = pdf.new(
        b"<< /Type /Page /Parent " + str(pages_id).encode() + b" 0 R "
        b"/Contents " + str(page1_content).encode() + b" 0 R "
        b"/Resources " + str(resources1).encode() + b" 0 R "
        b"/Annots [" + str(annot_id).encode() + b" 0 R] "
        b"/MediaBox [0 0 612 792] >>"
    )
    page2_id = pdf.new(
        b"<< /Type /Page /Parent " + str(pages_id).encode() + b" 0 R "
        b"/Contents " + str(page2_content).encode() + b" 0 R "
        b"/Resources " + str(resources2).encode() + b" 0 R "
        b"/MediaBox [0 0 612 792] >>"
    )
    pdf.set(
        pages_id,
        b"<< /Type /Pages /Kids [" + str(page1_id).encode() + b" 0 R "
        + str(page2_id).encode() + b" 0 R] /Count 2 >>",
    )

    xmp_id = pdf.new(
        b"<< /Type /Metadata /Subtype /XML >>\n"
        + stream_obj(b"<x:xmpmeta><r:li>" + esc(inside) + b"</r:li></x:xmpmeta>")
    )
    attachment_stream = pdf.new(
        b"<< /Params << /Size 32 >> >>\n"
        + stream_obj(b"attachment " + inside.encode())
    )
    filespec_id = pdf.new(
        b"<< /Type /Filespec /F (secret.txt) /EF << /F "
        + str(attachment_stream).encode() + b" 0 R >> >>"
    )
    names_id = pdf.new(
        b"<< /EmbeddedFiles << /Names [(secret.txt) "
        + str(filespec_id).encode() + b" 0 R] >> >>"
    )
    catalog_id = pdf.new(
        b"<< /Type /Catalog /Pages " + str(pages_id).encode() + b" 0 R "
        b"/Metadata " + str(xmp_id).encode() + b" 0 R "
        b"/Names " + str(names_id).encode() + b" 0 R "
        b"/OCProperties " + str(oc_id).encode() + b" 0 R >>"
    )
    base = pdf.to_bytes(catalog_id, info_id)

    # Append a genuine incremental revision carrying another sentinel. A
    # freshly written redacted output must not contain this old revision.
    legacy_id = pdf.next_id
    match = re.search(rb"startxref\s+(\d+)", base)
    previous_start = int(match.group(1)) if match else 0
    prefix = (
        b"\n"
        + str(legacy_id).encode()
        + b" 0 obj\n<< /LegacyRevision ("
        + esc(inside)
        + b") >>\nendobj\n"
    )
    offset = len(base) + 1  # the object starts just after the leading newline
    xref = (
        b"xref\n"
        + str(legacy_id).encode()
        + b" 1\n"
        + f"{offset:010d} 00000 n \n".encode("ascii")
    )
    trailer = (
        b"trailer\n<< /Size "
        + str(legacy_id + 1).encode()
        + b" /Root "
        + str(catalog_id).encode()
        + b" 0 R /Info "
        + str(info_id).encode()
        + b" 0 R /Prev "
        + str(previous_start).encode()
        + b" >>\n"
    )
    startxref = len(base) + len(prefix)
    addition = prefix + xref + trailer + b"startxref\n" + str(startxref).encode() + b"\n%%EOF\n"
    return base + addition


def occurrences(haystack: bytes, needle: str | bytes) -> int:
    token = needle.encode("utf-8") if isinstance(needle, str) else needle
    if not token:
        return 0
    return sum(
        1
        for index in range(len(haystack) - len(token) + 1)
        if haystack[index : index + len(token)] == token
    )


def stream_bodies(data: bytes) -> list[bytes]:
    """Extract raw stream bodies and their Flate-decompressed forms."""
    bodies: list[bytes] = []
    for match in re.finditer(rb"stream\r?\n", data):
        start = match.end()
        end = data.find(b"endstream", start)
        if end < 0:
            continue
        body = data[start:end].rstrip(b"\r\n")
        bodies.append(body)
        try:
            bodies.append(zlib.decompress(body))
        except zlib.error:
            pass
    return bodies


def scan(data: bytes, sentinel: str) -> dict[str, int]:
    streams = stream_bodies(data)
    return {
        "raw_bytes": occurrences(data, sentinel),
        "objects_and_streams": occurrences(b"\n".join(streams), sentinel),
        "literal_text": occurrences(b"\n".join(streams), b"(" + sentinel.encode() + b")"),
    }


def find_cli(explicit: str | None, build: bool) -> pathlib.Path:
    if explicit:
        candidate = pathlib.Path(explicit)
        if not candidate.is_file():
            raise SystemExit(f"CLI binary not found: {candidate}")
        return candidate
    repo = pathlib.Path(__file__).resolve().parents[3]
    candidate = repo / "target" / "debug" / "mpdfu"
    if not candidate.is_file():
        windows_candidate = candidate.with_suffix(".exe")
        if windows_candidate.is_file():
            candidate = windows_candidate
    if not candidate.is_file() and build:
        subprocess.run(
            ["cargo", "build", "-q", "-p", "mpdfu-cli"],
            cwd=repo,
            check=True,
        )
    if not candidate.is_file():
        raise SystemExit(
            f"CLI binary not found at {candidate}; run --build or pass --cli"
        )
    return candidate


def run_cli(cli: pathlib.Path, args: list[str]) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        [str(cli), *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="disposable output directory")
    parser.add_argument("--cli", help="path to the mpdfu binary")
    parser.add_argument("--build", action="store_true", help="build the CLI if missing")
    parser.add_argument("--sentinel", default=DEFAULT_SENTINEL)
    args = parser.parse_args(argv)

    out = pathlib.Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    for stale in ("sentinel.pdf", "redacted.pdf"):
        (out / stale).unlink(missing_ok=True)
    cli = find_cli(args.cli, args.build)
    fixture = out / "sentinel.pdf"
    fixture.write_bytes(build_fixture(args.sentinel, OUTSIDE_SENTINEL))

    result = run_cli(
        cli,
        [
            "--json",
            "redact",
            str(fixture),
            "--rect=" + ",".join(str(value) for value in RECT),
            "--yes",
            "--out",
            str(out / "redacted.pdf"),
        ],
    )
    if result.returncode != 0:
        print(f"FAIL: redact exited {result.returncode}")
        print(result.stdout.decode("utf-8", "replace"))
        print(result.stderr.decode("utf-8", "replace"))
        return 1

    output_path = out / "redacted.pdf"
    data = output_path.read_bytes()
    before = scan(fixture.read_bytes(), args.sentinel)
    after = scan(data, args.sentinel)
    checks: list[tuple[str, bool]] = []
    for view, count in before.items():
        checks.append((f"fixture contains targeted sentinel in {view}", count > 0))
    for view, count in after.items():
        checks.append((f"output has zero targeted sentinels in {view}", count == 0))
    kept = occurrences(data, OUTSIDE_SENTINEL)
    checks.append(("untouched page keeps its own text", kept > 0))
    visible_literal = occurrences(
        b"\n".join(stream_bodies(data)),
        b"(" + VISIBLE_OUTSIDE_SENTINEL.encode() + b")",
    )
    checks.append((
        "outside-rect text on the redacted page stays searchable",
        occurrences(data, VISIBLE_OUTSIDE_SENTINEL) > 0 and visible_literal > 0,
    ))

    inspect = run_cli(cli, ["--json", "inspect", str(output_path)])
    import json

    envelope: dict[str, Any] = json.loads(inspect.stdout.decode("utf-8"))
    checks.append(("output reopens with two pages", envelope.get("result", {}).get("page_count") == 2))
    checks.append(("redaction exit code is zero", result.returncode == 0))

    ok = True
    for label, passed in checks:
        print(f"{'PASS' if passed else 'FAIL'}: {label}")
        ok &= passed
    print(f"summary: {sum(1 for _, passed in checks if passed)}/{len(checks)} checks passed")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
