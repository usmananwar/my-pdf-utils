#!/usr/bin/env python3
"""Deterministic fixture/corpus builder for the shared verification toolkit.

Usage (from the repository root):

    python tools/verify/fixtures.py build --out <OUT_DIR> \
        [--categories core,malformed,images,containers,conversion,ocr,compare] \
        [--envelope-pages 2000] [--envelope-mb 0] [--malformed-count 120]
    python tools/verify/fixtures.py check --out <OUT_DIR>     # rebuild + compare hashes
    python tools/verify/fixtures.py clean --out <OUT_DIR>     # remove generated files

Notes
  * Every artifact is generated on demand into a caller-supplied directory;
    no binary fixtures are committed. Paths are repository-relative.
  * Outputs are byte-for-byte reproducible from a clean checkout: a manifest
    with size, SHA-256, category and a generic regeneration command is
    written to <OUT_DIR>/manifest.json. ``check`` rebuilds into a temporary
    directory and compares hashes.
  * Categories whose output truth is owned by a dedicated harness are emitted
    as small JSON truth manifests, never fabricated output files: conversion
    input expectations live here, while per-format output fidelity is measured
    by ``tools/verify/convert/fidelity.py``. CBR truth data uses deterministic
    stored-mode RAR4/RAR5 archives with generated image pages (see
    ``cbr_fixture``).
  * The encrypted sample reuses the independent pure-Python RC4 generator in
    tools/fixtures/generate_fixtures.py instead of duplicating it.

Requires Python 3.11+ and the standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import pathlib
import random
import shutil
import struct
import tempfile
import zlib
from typing import Any, Callable

from verify_common import FAIL, PASS, PENDING, REPO_ROOT, Report, relative, sha256_file

SEED = 20260101
DEFAULT_CATEGORIES = [
    "core",
    "malformed",
    "images",
    "containers",
    "conversion",
    "ocr",
    "compare",
]
ALL_CATEGORIES = [*DEFAULT_CATEGORIES, "envelope"]


# ---------------------------------------------------------------------------
# Minimal deterministic PDF writer (classic xref table)
# ---------------------------------------------------------------------------

def esc(text: str) -> bytes:
    return (
        text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)").encode("utf-8")
    )


def stream_obj(body: bytes) -> bytes:
    return b"<< /Length " + str(len(body)).encode() + b" >>\nstream\n" + body + b"\nendstream"


class Pdf:
    """In-memory PDF with fixed object numbering and a classic xref table."""

    def __init__(self, version: str = "1.7") -> None:
        self.version = version
        self.bodies: dict[int, bytes] = {}
        self.next_id = 1

    def new(self, body: bytes | None = None) -> int:
        object_id = self.next_id
        self.next_id += 1
        self.bodies[object_id] = body if body is not None else b""
        return object_id

    def set(self, object_id: int, body: bytes) -> None:
        self.bodies[object_id] = body

    def to_bytes(self, root_id: int, info_id: int | None, trailer_extra: bytes = b"") -> bytes:
        out = bytearray(f"%PDF-{self.version}\n".encode("ascii") + b"%\xe2\xe3\xcf\xd3\n")
        offsets: dict[int, int] = {}
        for object_id in sorted(self.bodies):
            offsets[object_id] = len(out)
            out += f"{object_id} 0 obj\n".encode("ascii")
            out += self.bodies[object_id]
            out += b"\nendobj\n"
        xref_start = len(out)
        size = self.next_id
        out += f"xref\n0 {size}\n0000000000 65535 f \n".encode("ascii")
        for object_id in range(1, size):
            out += f"{offsets[object_id]:010} 00000 n \n".encode("ascii")
        out += b"trailer\n<< /Size " + str(size).encode("ascii")
        out += b" /Root " + str(root_id).encode("ascii") + b" 0 R"
        if info_id is not None:
            out += b" /Info " + str(info_id).encode("ascii") + b" 0 R"
        out += trailer_extra + b" >>\nstartxref\n"
        out += str(xref_start).encode("ascii") + b"\n%%EOF\n"
        return bytes(out)


class StreamingPdf:
    """Write a PDF directly to a file, allowing very large stream objects."""

    def __init__(self, handle: Any, version: str = "1.7") -> None:
        self.handle = handle
        self.offsets: dict[int, int] = {}
        self.next_id = 1
        handle.write(f"%PDF-{version}\n".encode("ascii") + b"%\xe2\xe3\xcf\xd3\n")

    def _begin(self) -> int:
        object_id = self.next_id
        self.next_id += 1
        self.offsets[object_id] = self.handle.tell()
        self.handle.write(f"{object_id} 0 obj\n".encode("ascii"))
        return object_id

    def body(self, data: bytes) -> int:
        object_id = self._begin()
        self.handle.write(data + b"\nendobj\n")
        return object_id

    def write_at(self, object_id: int, data: bytes) -> None:
        """Write a previously reserved object id at the current position."""
        self.offsets[object_id] = self.handle.tell()
        self.handle.write(f"{object_id} 0 obj\n".encode("ascii") + data + b"\nendobj\n")

    def big_stream(self, dictionary: bytes, total: int, chunk: bytes) -> int:
        """Write a /Length ``total`` stream from repeated ``chunk`` blocks."""
        object_id = self._begin()
        self.handle.write(
            dictionary.rstrip()
            .replace(b">>", b" /Length " + str(total).encode("ascii") + b" >>", 1)
            + b"\nstream\n"
        )
        written = 0
        while written < total:
            piece = chunk[: total - written]
            self.handle.write(piece)
            written += len(piece)
        self.handle.write(b"\nendstream\nendobj\n")
        return object_id

    def finish(self, root_id: int, info_id: int | None) -> None:
        handle = self.handle
        start = handle.tell()
        size = self.next_id
        handle.write(f"xref\n0 {size}\n0000000000 65535 f \n".encode("ascii"))
        for object_id in range(1, size):
            handle.write(f"{self.offsets[object_id]:010} 00000 n \n".encode("ascii"))
        handle.write(b"trailer\n<< /Size " + str(size).encode("ascii"))
        handle.write(b" /Root " + str(root_id).encode("ascii") + b" 0 R")
        if info_id is not None:
            handle.write(b" /Info " + str(info_id).encode("ascii") + b" 0 R")
        handle.write(
            b" >>\nstartxref\n" + str(start).encode("ascii") + b"\n%%EOF\n"
        )


def build_pdf(spec: dict[str, Any]) -> bytes:
    """Assemble a small PDF from a declarative spec (all ids pre-reserved)."""
    pages: list[dict[str, Any]] = spec.get("pages", [{"text": "Fixture page one"}])
    pdf = Pdf(spec.get("version", "1.7"))
    info_id = pdf.new(
        b"<< /Title (" + esc(spec.get("title", "Fixture Document"))
        + b") /Author (Fixture Author) /Creator (tools/verify fixture builder) >>"
    )
    font_id = pdf.new(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")
    pages_id = pdf.new()

    needs_image = any(page.get("image") for page in pages)
    image_id: int | None = None
    if needs_image:
        pixels = bytes([255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0])
        image_id = pdf.new(
            b"<< /Type /XObject /Subtype /Image /Width 2 /Height 2 "
            b"/ColorSpace /DeviceRGB /BitsPerComponent 8 >>\n"
            + stream_obj(pixels)
        )

    # Reserve ids for pages, their content and annotations.
    layout: list[dict[str, Any]] = []
    for page in pages:
        content_id = pdf.new()
        annot_ids: list[int] = []
        if spec.get("annotations"):
            annot_ids.extend([pdf.new(), pdf.new()])
        widget_id: int | None = None
        field_id: int | None = None
        if spec.get("form") and not layout:
            widget_id = pdf.new()
            field_id = pdf.new()
            annot_ids.append(widget_id)
        page_id = pdf.new()
        layout.append(
            {
                "page": page,
                "content_id": content_id,
                "annot_ids": annot_ids,
                "page_id": page_id,
                "widget_id": widget_id,
                "field_id": field_id,
            }
        )

    # Fill page-level objects now that every referenced id exists.
    for index, entry in enumerate(layout):
        page = entry["page"]
        ops = bytearray(b"0 0 1 rg 100 100 200 80 re f\n0 g\n")
        if page.get("image"):
            ops += b"q 200 0 0 200 100 500 cm /Im1 Do Q\n"
        if page.get("text"):
            ops += b"BT /F1 24 Tf 100 700 Td (" + esc(str(page["text"])) + b") Tj ET\n"
        pdf.set(entry["content_id"], stream_obj(bytes(ops)))

        if spec.get("annotations") and len(entry["annot_ids"]) >= 2:
            text_id, link_id = entry["annot_ids"][0], entry["annot_ids"][1]
            pdf.set(
                text_id,
                b"<< /Type /Annot /Subtype /Text /Rect [100 600 120 620] "
                b"/Contents (note text) /T (Note) /Open true /P "
                + str(entry["page_id"]).encode("ascii")
                + b" 0 R >>",
            )
            pdf.set(
                link_id,
                b"<< /Type /Annot /Subtype /Link /Rect [100 650 300 670] "
                b"/Border [0 0 0] /Dest ["
                + str(entry["page_id"]).encode("ascii")
                + b" 0 R /Fit] /P "
                + str(entry["page_id"]).encode("ascii")
                + b" 0 R >>",
            )
        if entry["widget_id"] is not None and entry["field_id"] is not None:
            pdf.set(
                entry["field_id"],
                b"<< /FT /Tx /T (name) /V (Ada Lovelace) /DA (/F1 12 Tf 0 g) /Kids ["
                + str(entry["widget_id"]).encode("ascii")
                + b" 0 R] >>",
            )
            pdf.set(
                entry["widget_id"],
                b"<< /Type /Annot /Subtype /Widget /Rect [100 500 320 524] /Parent "
                + str(entry["field_id"]).encode("ascii")
                + b" 0 R /P "
                + str(entry["page_id"]).encode("ascii")
                + b" 0 R /F 4 >>",
            )

        width = page.get("width", 612)
        height = page.get("height", 792)
        page_dict = bytearray(
            b"<< /Type /Page /Parent "
            + str(pages_id).encode("ascii")
            + b" 0 R /Contents "
            + str(entry["content_id"]).encode("ascii")
            + b" 0 R /MediaBox [0 0 "
            + str(width).encode("ascii")
            + b" "
            + str(height).encode("ascii")
            + b"] "
        )
        if page.get("rotate"):
            page_dict += b"/Rotate " + str(page["rotate"]).encode("ascii") + b" "
        if page.get("crop"):
            box = " ".join(str(value) for value in page["crop"])
            page_dict += b"/CropBox [" + box.encode("ascii") + b"] "
        if entry["annot_ids"]:
            refs = " ".join(f"{item} 0 R" for item in entry["annot_ids"])
            page_dict += b"/Annots [" + refs.encode("ascii") + b"] "
        page_dict += b">>"
        pdf.set(entry["page_id"], bytes(page_dict))

    # Pages tree.
    kids = " ".join(f"{entry['page_id']} 0 R" for entry in layout)
    resources = b"<< /Font << /F1 " + str(font_id).encode("ascii") + b" 0 R >> "
    if image_id is not None:
        resources += b"/XObject << /Im1 " + str(image_id).encode("ascii") + b" 0 R >> "
    resources += b">>"
    pdf.set(
        pages_id,
        b"<< /Type /Pages /Kids [" + kids.encode("ascii") + b"] /Count "
        + str(len(layout)).encode("ascii")
        + b" /Resources " + resources + b" /MediaBox [0 0 612 792] >>",
    )

    catalog_extras: list[bytes] = []

    outlines = spec.get("outlines", [])
    if outlines:
        root_id = pdf.new()
        item_ids = [pdf.new() for _ in outlines]
        for index, (title, _level, page_no) in enumerate(outlines):
            target = layout[min(max(page_no - 1, 0), len(layout) - 1)]["page_id"]
            item = bytearray(
                b"<< /Title (" + esc(title) + b") /Parent "
                + str(root_id).encode("ascii")
                + b" 0 R /Dest [" + str(target).encode("ascii") + b" 0 R /Fit] /Count 0 "
            )
            if index:
                item += b"/Prev " + str(item_ids[index - 1]).encode("ascii") + b" 0 R "
            if index + 1 < len(item_ids):
                item += b"/Next " + str(item_ids[index + 1]).encode("ascii") + b" 0 R "
            item += b">>"
            pdf.set(item_ids[index], bytes(item))
        root = bytearray(
            b"<< /Type /Outlines /Count " + str(len(item_ids)).encode("ascii") + b" "
        )
        if item_ids:
            root += b"/First " + str(item_ids[0]).encode("ascii") + b" 0 R /Last "
            root += str(item_ids[-1]).encode("ascii") + b" 0 R "
        root += b">>"
        pdf.set(root_id, bytes(root))
        catalog_extras.append(b"/Outlines " + str(root_id).encode("ascii") + b" 0 R")

    if spec.get("form"):
        field_id = next(e["field_id"] for e in layout if e["field_id"] is not None)
        acroform_id = pdf.new(
            b"<< /Fields [" + str(field_id).encode("ascii") + b" 0 R] /DA (/F1 12 Tf 0 g) >>"
        )
        catalog_extras.append(b"/AcroForm " + str(acroform_id).encode("ascii") + b" 0 R")

    if spec.get("signature") or spec.get("signature_invalid"):
        # Structurally valid signature object in both cases. The "invalid"
        # variant carries an inconsistent /ByteRange, i.e. a cryptographic
        # negative case rather than a parse failure.
        byte_range = b"[0 0 0 0]" if not spec.get("signature_invalid") else b"[0 1 2 3]"
        sig_id = pdf.new(
            b"<< /Type /Sig /Filter /ExampleSignatureHandler /ByteRange "
            + byte_range
            + b" /Contents <0000000000000000> >>"
        )
        catalog_extras.append(
            b"/Perms << /DocMDP " + str(sig_id).encode("ascii") + b" 0 R >>"
        )

    if spec.get("attachment"):
        payload = b"attachment-body\n"
        stream_id = pdf.new(b">>\n" + stream_obj(payload))  # replaced below with /Params form
        pdf.set(
            stream_id,
            b"<< /Params << /Size " + str(len(payload)).encode("ascii")
            + b" /Subtype /text#2Fplain >> >>\n" + stream_obj(payload),
        )
        filespec_id = pdf.new(
            b"<< /Type /Filespec /F (data.txt) /UF (data.txt) /Desc (Fixture attachment) "
            b"/EF << /F " + str(stream_id).encode("ascii") + b" 0 R >> >>"
        )
        names_id = pdf.new(
            b"<< /EmbeddedFiles << /Names [(data.txt) "
            + str(filespec_id).encode("ascii")
            + b" 0 R] >> >>"
        )
        catalog_extras.append(b"/Names " + str(names_id).encode("ascii") + b" 0 R")

    if spec.get("tagged"):
        catalog_extras.append(b"/MarkInfo << /Marked true >> /StructTreeRoot << /Type /StructTreeRoot >>")

    catalog_id = pdf.new()
    catalog = b"<< /Type /Catalog /Pages " + str(pages_id).encode("ascii") + b" 0 R "
    for extra in catalog_extras:
        catalog += extra + b" "
    catalog += b">>"
    pdf.set(catalog_id, catalog)
    return pdf.to_bytes(root_id=catalog_id, info_id=info_id)


# ---------------------------------------------------------------------------
# Image writers (zlib/struct only)
# ---------------------------------------------------------------------------

def png_bytes(width: int, height: int, rgb: bytes) -> bytes:
    def chunk(kind: bytes, payload: bytes) -> bytes:
        return (
            struct.pack(">I", len(payload))
            + kind
            + payload
            + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)
        )

    raw = bytearray()
    stride = width * 3
    for row in range(height):
        raw.append(0)  # filter type: none
        raw += rgb[row * stride : (row + 1) * stride]
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def bmp_bytes(width: int, height: int, rgb: bytes) -> bytes:
    row_size = ((width * 3 + 3) // 4) * 4
    pixel_data = bytearray()
    for row in reversed(range(height)):
        line = bytearray(rgb[row * width * 3 : (row + 1) * width * 3])
        line += b"\x00" * (row_size - len(line))
        pixel_data += line
    file_size = 54 + row_size * height
    header = struct.pack(
        "<2sIHHI", b"BM", file_size, 0, 0, 54
    ) + struct.pack(
        "<IiiHHIIiiII", 40, width, height, 1, 24, 0, len(pixel_data), 2835, 2835, 0, 0
    )
    return header + bytes(pixel_data)


def ppm_bytes(width: int, height: int, rgb: bytes) -> bytes:
    return f"P6\n{width} {height}\n255\n".encode("ascii") + rgb


# ---------------------------------------------------------------------------
# Tiny stored-mode RAR writers for CBR truth data (BSD-compatible fixtures)
# ---------------------------------------------------------------------------

def rar_vint(value: int) -> bytes:
    out = bytearray()
    while value >= 0x80:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def rar4_block(kind: int, flags: int, body: bytes) -> bytes:
    header = bytes([kind]) + struct.pack("<HH", flags, len(body) + 7) + body
    return struct.pack("<H", zlib.crc32(header) & 0xFFFF) + header


def rar5_header(kind: int, flags: int, body: bytes) -> bytes:
    payload = rar_vint(kind) + rar_vint(flags) + body
    size = rar_vint(len(payload))
    return struct.pack("<I", zlib.crc32(size + payload) & 0xFFFFFFFF) + size + payload


def cbr_fixture(version: int) -> bytes:
    """Small RAR4/RAR5 archive with generated, numbered image pages.

    Only stored (uncompressed) entries are emitted. The writer is fully
    deterministic and uses the standard library; no external archive tool,
    copyrighted comic, or unlicensed asset is involved.
    """
    pages: list[tuple[str, bytes]] = [
        ("page-1.png", png_bytes(4, 4, bytes((255, 0, 0)) * 16)),
        ("page-10.png", png_bytes(4, 4, bytes((0, 255, 0)) * 16)),
        ("page-2.png", png_bytes(4, 4, bytes((0, 0, 255)) * 16)),
        ("notes.txt", b"not a page\n"),
    ]
    out = bytearray(
        b"Rar!\x1a\x07\x00" if version == 4 else b"Rar!\x1a\x07\x01\x00"
    )
    if version == 4:
        out += rar4_block(0x73, 0, b"\x00" * 6)
        for name, data in pages:
            name_bytes = name.encode("utf-8")
            body = (
                struct.pack("<II", len(data), len(data))
                + bytes([3])
                + struct.pack("<I", zlib.crc32(data) & 0xFFFFFFFF)
                + struct.pack("<I", 0)
                + bytes([20, 0x30])
                + struct.pack("<H", len(name_bytes))
                + struct.pack("<I", 0o644)
                + name_bytes
            )
            out += rar4_block(0x74, 0, body) + data
        out += rar4_block(0x7B, 0x4000, b"")
    else:
        out += rar5_header(1, 0, rar_vint(0))
        for name, data in pages:
            name_bytes = name.encode("utf-8")
            body = (
                rar_vint(len(data))
                + rar_vint(0x04)
                + rar_vint(len(data))
                + rar_vint(0o644)
                + struct.pack("<I", zlib.crc32(data) & 0xFFFFFFFF)
                + rar_vint(0)
                + rar_vint(1)
                + rar_vint(len(name_bytes))
                + name_bytes
            )
            out += rar5_header(2, 0x02, body) + data
        out += rar5_header(5, 0, b"")
    return bytes(out)


def pattern_rgb(width: int, height: int) -> bytes:
    out = bytearray()
    for y in range(height):
        for x in range(width):
            out += bytes(((x * 17) % 256, (y * 29) % 256, ((x + y) * 11) % 256))
    return bytes(out)


# ---------------------------------------------------------------------------
# Tiny 5x7 bitmap font for OCR ground truth
# ---------------------------------------------------------------------------

FONT: dict[str, list[str]] = {
    "A": ["01110", "10001", "10001", "11111", "10001", "10001", "10001"],
    "B": ["11110", "10001", "10001", "11110", "10001", "10001", "11110"],
    "C": ["01111", "10000", "10000", "10000", "10000", "10000", "01111"],
    "D": ["11110", "10001", "10001", "10001", "10001", "10001", "11110"],
    "E": ["11111", "10000", "10000", "11110", "10000", "10000", "11111"],
    "F": ["11111", "10000", "10000", "11110", "10000", "10000", "10000"],
    "G": ["01111", "10000", "10000", "10111", "10001", "10001", "01111"],
    "H": ["10001", "10001", "10001", "11111", "10001", "10001", "10001"],
    "I": ["11111", "00100", "00100", "00100", "00100", "00100", "11111"],
    "J": ["00111", "00010", "00010", "00010", "10010", "10010", "01100"],
    "K": ["10001", "10010", "10100", "11000", "10100", "10010", "10001"],
    "L": ["10000", "10000", "10000", "10000", "10000", "10000", "11111"],
    "M": ["10001", "11011", "10101", "10101", "10001", "10001", "10001"],
    "N": ["10001", "11001", "10101", "10011", "10001", "10001", "10001"],
    "O": ["01110", "10001", "10001", "10001", "10001", "10001", "01110"],
    "P": ["11110", "10001", "10001", "11110", "10000", "10000", "10000"],
    "Q": ["01110", "10001", "10001", "10001", "10101", "10010", "01101"],
    "R": ["11110", "10001", "10001", "11110", "10100", "10010", "10001"],
    "S": ["01111", "10000", "10000", "01110", "00001", "00001", "11110"],
    "T": ["11111", "00100", "00100", "00100", "00100", "00100", "00100"],
    "U": ["10001", "10001", "10001", "10001", "10001", "10001", "01110"],
    "V": ["10001", "10001", "10001", "10001", "10001", "01010", "00100"],
    "W": ["10001", "10001", "10001", "10101", "10101", "11011", "10001"],
    "X": ["10001", "10001", "01010", "00100", "01010", "10001", "10001"],
    "Y": ["10001", "10001", "01010", "00100", "00100", "00100", "00100"],
    "Z": ["11111", "00001", "00010", "00100", "01000", "10000", "11111"],
    "0": ["01110", "10011", "10101", "10101", "11001", "10001", "01110"],
    "1": ["00100", "01100", "00100", "00100", "00100", "00100", "01110"],
    "2": ["01110", "10001", "00001", "00110", "01000", "10000", "11111"],
    "3": ["11110", "00001", "00001", "01110", "00001", "00001", "11110"],
    "4": ["00010", "00110", "01010", "10010", "11111", "00010", "00010"],
    "5": ["11111", "10000", "11110", "00001", "00001", "10001", "01110"],
    "6": ["00110", "01000", "10000", "11110", "10001", "10001", "01110"],
    "7": ["11111", "00001", "00010", "00100", "01000", "01000", "01000"],
    "8": ["01110", "10001", "10001", "01110", "10001", "10001", "01110"],
    "9": ["01110", "10001", "10001", "01111", "00001", "00001", "01110"],
    " ": ["00000", "00000", "00000", "00000", "00000", "00000", "00000"],
}


def render_text(text: str, scale: int = 4) -> tuple[int, int, bytes, list[dict[str, Any]]]:
    glyph_w = 5 * scale
    gap = scale
    width = len(text) * (glyph_w + gap)
    height = 7 * scale
    pixels = bytearray(b"\x00" * (width * height * 3))
    words: list[dict[str, Any]] = []
    word_start = 0
    for index, char in enumerate(text):
        rows = FONT.get(char.upper(), FONT[" "])
        x0 = index * (glyph_w + gap)
        for row, bits in enumerate(rows):
            for col, bit in enumerate(bits):
                if bit == "1":
                    for dy in range(scale):
                        for dx in range(scale):
                            px = x0 + col * scale + dx
                            py = row * scale + dy
                            pos = (py * width + px) * 3
                            pixels[pos : pos + 3] = b"\xff\xff\xff"
        if char == " ":
            words.append(
                {
                    "text": text[word_start:index],
                    "x": word_start * (glyph_w + gap),
                    "width": (index - word_start) * (glyph_w + gap),
                }
            )
            word_start = index + 1
    if word_start < len(text):
        words.append(
            {
                "text": text[word_start:],
                "x": word_start * (glyph_w + gap),
                "width": (len(text) - word_start) * (glyph_w + gap),
            }
        )
    return width, height, bytes(pixels), [
        {"text": word["text"], "bbox": [word["x"], 0, word["x"] + word["width"], height]}
        for word in words
        if word["text"]
    ]


# ---------------------------------------------------------------------------
# Category builders
# ---------------------------------------------------------------------------

Entry = dict[str, Any]


class Corpus:
    def __init__(self, out_dir: pathlib.Path, params: dict[str, Any]) -> None:
        self.dir = out_dir
        self.params = params
        self.entries: list[Entry] = []

    def add(self, name: str, category: str, command: str, note: str = "") -> pathlib.Path:
        path = self.dir / name
        self.entries.append(
            {
                "path": name,
                "category": category,
                "size_bytes": path.stat().st_size,
                "sha256": sha256_file(path),
                "regenerate": command,
                "note": note,
            }
        )
        return path

    def add_bytes(
        self, name: str, data: bytes, category: str, command: str, note: str = ""
    ) -> pathlib.Path:
        path = self.dir / name
        path.write_bytes(data)
        return self.add(name, category, command, note)

    def add_text(
        self, name: str, text: str, category: str, command: str, note: str = ""
    ) -> pathlib.Path:
        return self.add_bytes(name, text.encode("utf-8"), category, command, note)

    def manifest(self) -> pathlib.Path:
        payload = {
            "schema": 1,
            "generator": "tools/verify/fixtures.py",
            "build_params": self.params,
            "note": (
                "All artifacts are original and generated locally. No third-party "
                "documents are used. Rebuild with 'fixtures.py check' to verify hashes."
            ),
            "artifacts": sorted(self.entries, key=lambda e: e["path"]),
        }
        path = self.dir / "manifest.json"
        path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        return path


def _regen(category: str) -> str:
    return f"python tools/verify/fixtures.py build --out <OUT_DIR> --categories {category}"


def build_core(corpus: Corpus) -> None:
    command = _regen("core")
    core_specs: list[tuple[str, dict[str, Any]]] = [
        (
            "basic.pdf",
            {"title": "Basic Fixture", "pages": [{"text": "Page one"}, {"text": "Page two"}]},
        ),
        (
            "multipage.pdf",
            {
                "title": "Multi-page Fixture",
                "pages": [{"text": f"Page {n}"} for n in range(1, 6)],
            },
        ),
        ("version-1_4.pdf", {"version": "1.4", "title": "Version 1.4 Fixture"}),
        ("version-1_5.pdf", {"version": "1.5", "title": "Version 1.5 Fixture"}),
        ("version-1_7.pdf", {"version": "1.7", "title": "Version 1.7 Fixture"}),
        ("version-2_0.pdf", {"version": "2.0", "title": "Version 2.0 Fixture"}),
        (
            "geometry-letter.pdf",
            {"pages": [{"text": "Letter", "width": 612, "height": 792}]},
        ),
        (
            "geometry-a4.pdf",
            {"pages": [{"text": "A4", "width": 595, "height": 842}]},
        ),
        (
            "geometry-custom.pdf",
            {"pages": [{"text": "Custom", "width": 400, "height": 400}]},
        ),
        ("rotation-90.pdf", {"pages": [{"text": "Rotated", "rotate": 90}]}),
        ("rotation-180.pdf", {"pages": [{"text": "Rotated", "rotate": 180}]}),
        (
            "outlines.pdf",
            {
                "outlines": [
                    ("Chapter 1", 1, 1),
                    ("Section 1.1", 2, 2),
                    ("Chapter 2", 1, 3),
                ],
                "pages": [{"text": "One"}, {"text": "Two"}, {"text": "Three"}],
            },
        ),
        ("annotations.pdf", {"annotations": True}),
        ("form.pdf", {"form": True}),
        ("signature.pdf", {"signature": True}),
        ("signature-invalid.pdf", {"signature_invalid": True}),
        ("scan-image-only.pdf", {"pages": [{"text": "", "image": True}]}),
        ("tagged.pdf", {"tagged": True}),
        ("attachment.pdf", {"attachment": True}),
    ]
    for name, spec in core_specs:
        corpus.add_bytes(name, build_pdf(spec), "core", command)

    # Encrypted fixture: reuse the independent RC4 generator verbatim.
    gen_path = REPO_ROOT / "tools" / "fixtures" / "generate_fixtures.py"
    spec_obj = importlib.util.spec_from_file_location("verify_fixture_gen", gen_path)
    if spec_obj is None or spec_obj.loader is None:  # pragma: no cover - defensive
        raise RuntimeError("cannot load tools/fixtures/generate_fixtures.py")
    module = importlib.util.module_from_spec(spec_obj)
    spec_obj.loader.exec_module(module)
    trailer_id = (
        b" /ID ["
        + module.hex_string(module.FILE_ID)
        + b" "
        + module.hex_string(module.FILE_ID)
        + b"]"
    )
    encrypted = module.assemble(
        module.encrypted_objects(),
        root_id=8,
        info_id=1,
        trailer_extra=trailer_id + b" /Encrypt 9 0 R",
    )
    corpus.add_bytes(
        "encrypted-rc4.pdf",
        encrypted,
        "core",
        "python tools/fixtures/generate_fixtures.py <OUT_DIR>",
        "fixture passwords only; documented in tools/fixtures/generate_fixtures.py",
    )


def build_malformed(corpus: Corpus, count: int) -> None:
    command = _regen("malformed")
    base = build_pdf(
        {"title": "Malformed Seed", "pages": [{"text": "Seed page"}, {"text": "Second"}]}
    )
    rng = random.Random(SEED)
    variants: list[bytes] = [
        b"",
        b"%PDF-1.7\n",
        base[:20],
        base[: len(base) // 3],
        base[: len(base) // 2],
        base[: len(base) - 1],
        base.replace(b"%%EOF", b""),
        base.replace(b"xref", b"XREF"),
        base.replace(b"/Root", b"/R00t"),
        base.replace(b"0000000000", b"9999999999"),
        b"%PDF-9.9\n" + base[base.find(b"\n") + 1 :],
        b"%PDF-1.7\n" + b"1 0 obj\n<< /Type /Catalog " * 40,
    ]
    while len(variants) < count:
        data = bytearray(base)
        for _ in range(rng.randint(1, 4)):
            if not data:
                break
            position = rng.randrange(len(data))
            data[position] = rng.randrange(256)
        variants.append(bytes(data))
    for index, data in enumerate(variants[:count]):
        corpus.add_bytes(
            f"malformed-{index:03d}.pdf",
            data,
            "malformed",
            command,
            "fuzz input: must produce a typed error, never a panic or hang",
        )


def build_images(corpus: Corpus) -> None:
    command = _regen("images")
    for size in (2, 16, 64):
        rgb = pattern_rgb(size, size)
        corpus.add_bytes(f"pattern-{size}x{size}.png", png_bytes(size, size, rgb), "images", command)
        corpus.add_bytes(f"pattern-{size}x{size}.bmp", bmp_bytes(size, size, rgb), "images", command)
        corpus.add_bytes(f"pattern-{size}x{size}.ppm", ppm_bytes(size, size, rgb), "images", command)


def _zip_bytes(files: list[tuple[str, bytes]], compress: bool) -> bytes:
    import io
    import zipfile

    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in files:
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = (
                zipfile.ZIP_DEFLATED if compress and name != "mimetype" else zipfile.ZIP_STORED
            )
            info.external_attr = 0o644 << 16
            archive.writestr(info, data)
    return buffer.getvalue()


def build_containers(corpus: Corpus) -> None:
    command = _regen("containers")
    container_xml = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">'
        '<rootfiles><rootfile full-path="OEBPS/content.opf" '
        'media-type="application/oebps-package+xml"/></rootfiles></container>\n'
    )
    content_opf = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">'
        '<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">'
        '<dc:title>Generated Fixture</dc:title><dc:language>en</dc:language>'
        '<dc:identifier id="id">fixture-0001</dc:identifier></metadata>'
        '<manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" '
        'properties="nav"/><item id="ch1" href="chapter.xhtml" '
        'media-type="application/xhtml+xml"/></manifest>'
        '<spine><itemref idref="ch1"/></spine></package>\n'
    )
    chapter = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter</title></head>'
        '<body><h1>Generated Fixture</h1><p>Locally generated content.</p></body></html>\n'
    )
    nav = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Nav</title></head>'
        '<body><nav><ol><li><a href="chapter.xhtml">Chapter</a></li></ol></nav></body></html>\n'
    )
    corpus.add_bytes(
        "fixture.epub",
        _zip_bytes(
            [
                ("mimetype", b"application/epub+zip"),
                ("META-INF/container.xml", container_xml.encode()),
                ("OEBPS/content.opf", content_opf.encode()),
                ("OEBPS/chapter.xhtml", chapter.encode()),
                ("OEBPS/nav.xhtml", nav.encode()),
            ],
            compress=True,
        ),
        "containers",
        command,
    )
    cover = png_bytes(8, 8, pattern_rgb(8, 8))
    corpus.add_bytes(
        "fixture.cbz",
        _zip_bytes([("page-001.png", cover), ("page-002.png", cover)], compress=False),
        "containers",
        command,
    )
    # Real RAR4/RAR5 archives with generated image pages. These are read by
    # the reader's separate bsdtar/libarchive helper; no archive entries are
    # extracted to disk by the product.
    for version in (4, 5):
        corpus.add_bytes(
            f"fixture-rar{version}.cbr",
            cbr_fixture(version),
            "containers",
            command,
        )


def build_conversion(corpus: Corpus) -> None:
    command = _regen("conversion")
    corpus.add_text("sample.txt", "Generated fixture\nLine two\n", "conversion", command)
    corpus.add_text(
        "sample.html",
        "<!doctype html><html><head><title>Fixture</title></head>"
        "<body><h1>Fixture</h1><p>Generated content.</p></body></html>\n",
        "conversion",
        command,
    )
    corpus.add_text(
        "sample.rtf",
        "{\\rtf1\\ansi {\\b Fixture}\\par Generated content.\\par}\n",
        "conversion",
        command,
    )
    corpus.add_text(
        "conversion-input-truth.json",
        json.dumps(
            {
                "status": "READY",
                "inputs": {
                    "sample.txt": {"expected_text": ["Generated fixture", "Line two"]},
                    "sample.html": {"expected_text": ["Fixture", "Generated content."]},
                    "sample.rtf": {"expected_text": ["Fixture", "Generated content."]},
                },
                "output_truth": (
                    "Per-format output truth for TXT/HTML/RTF/DOCX/XLSX/PPTX/images/PDF-A "
                    "is generated and scored by tools/verify/convert/fidelity.py; see "
                    "tools/verify/convert/README.md."
                ),
            },
            indent=2,
            sort_keys=True,
        ),
        "conversion",
        command,
        "deterministic input expectations; output fidelity is measured by the convert harness",
    )


def build_ocr(corpus: Corpus) -> None:
    command = _regen("ocr")
    truth: dict[str, Any] = {"font": "embedded 5x7 bitmap", "samples": []}
    for index, text in enumerate(("HELLO WORLD 2026", "PDF 12345"), start=1):
        width, height, rgb, boxes = render_text(text)
        name = f"ocr-{index:02d}"
        corpus.add_bytes(f"{name}.png", png_bytes(width, height, rgb), "ocr", command)
        corpus.add_bytes(f"{name}.ppm", ppm_bytes(width, height, rgb), "ocr", command)
        truth["samples"].append(
            {"image": f"{name}.png", "text": text, "words": boxes}
        )
    corpus.add_text(
        "ocr-truth.json",
        json.dumps(truth, indent=2, sort_keys=True),
        "ocr",
        command,
        "word-level bounding boxes in pixels",
    )


def build_compare(corpus: Corpus) -> None:
    command = _regen("compare")
    base = {
        "title": "Comparison Base",
        "pages": [{"text": "Common text"}, {"text": "Second page"}],
    }
    changed = {
        "title": "Comparison Changed",
        "pages": [{"text": "Changed text"}, {"text": "Second page"}],
        "annotations": True,
    }
    corpus.add_bytes("compare-a.pdf", build_pdf(base), "compare", command)
    corpus.add_bytes("compare-b.pdf", build_pdf(changed), "compare", command)
    corpus.add_text(
        "compare-manifest.json",
        json.dumps(
            {
                "pair": ["compare-a.pdf", "compare-b.pdf"],
                "planted_differences": [
                    "page 1 text changed",
                    "annotations added on page 1",
                    "metadata title changed",
                ],
            },
            indent=2,
        ),
        "compare",
        command,
    )


def build_envelope(corpus: Corpus, pages: int, target_mb: int) -> None:
    command = (
        "python tools/verify/fixtures.py build --out <OUT_DIR> "
        f"--categories envelope --envelope-pages {pages} --envelope-mb {target_mb}"
    )
    name = f"envelope-{pages}p.pdf"
    path = corpus.dir / name
    with open(path, "wb") as handle:
        pdf = StreamingPdf(handle)
        info_id = pdf.body(
            b"<< /Title (Large Envelope Fixture) /Producer (tools/verify fixture builder) >>"
        )
        font_id = pdf.body(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")
        pages_id = pdf.next_id
        pdf.next_id += 1
        page_ids: list[int] = []
        for number in range(1, pages + 1):
            content = (
                b"BT /F1 12 Tf 20 20 Td (Envelope page "
                + str(number).encode("ascii")
                + b") Tj ET\n"
            )
            content_id = pdf.body(stream_obj(content))
            page_id = pdf.body(
                b"<< /Type /Page /Parent "
                + str(pages_id).encode("ascii")
                + b" 0 R /Contents "
                + str(content_id).encode("ascii")
                + b" 0 R /MediaBox [0 0 612 792] >>"
            )
            page_ids.append(page_id)
        kids = " ".join(f"{pid} 0 R" for pid in page_ids)
        pdf.write_at(
            pages_id,
            b"<< /Type /Pages /Kids [" + kids.encode("ascii") + b"] /Count "
            + str(pages).encode("ascii")
            + b" /Resources << /Font << /F1 " + str(font_id).encode("ascii")
            + b" 0 R >> >> /MediaBox [0 0 612 792] >>",
        )
        if target_mb > 0:
            chunk = b"% padding-" + b"A" * 1014 + b"\n"
            pdf.big_stream(b"<< /Type /EmbeddedFile >>", target_mb * 1024 * 1024, chunk)
        catalog_id = pdf.body(
            b"<< /Type /Catalog /Pages " + str(pages_id).encode("ascii") + b" 0 R >>"
        )
        pdf.finish(catalog_id, info_id)
    corpus.add(
        name,
        "envelope",
        command,
        f"generated on demand: {pages} pages, {target_mb} MB padding",
    )


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def build(corpus_dir: pathlib.Path, args: argparse.Namespace, report: Report) -> None:
    corpus_dir.mkdir(parents=True, exist_ok=True)
    params = {
        "categories": args.categories,
        "malformed_count": args.malformed_count,
        "envelope_pages": args.envelope_pages,
        "envelope_mb": args.envelope_mb,
        "seed": SEED,
    }
    corpus = Corpus(corpus_dir, params)
    try:
        if "core" in args.categories:
            build_core(corpus)
        if "malformed" in args.categories:
            build_malformed(corpus, args.malformed_count)
        if "images" in args.categories:
            build_images(corpus)
        if "containers" in args.categories:
            build_containers(corpus)
        if "conversion" in args.categories:
            build_conversion(corpus)
        if "ocr" in args.categories:
            build_ocr(corpus)
        if "compare" in args.categories:
            build_compare(corpus)
        if "envelope" in args.categories:
            if args.envelope_pages < 1 or args.envelope_pages > 2000:
                raise ValueError("--envelope-pages must be between 1 and 2000")
            if args.envelope_mb < 0 or args.envelope_mb > 500:
                raise ValueError("--envelope-mb must be between 0 and 500")
            build_envelope(corpus, args.envelope_pages, args.envelope_mb)
    except (OSError, ValueError, RuntimeError) as exc:
        report.fail("build", str(exc))
        return
    manifest = corpus.manifest()
    report.ok(
        "build",
        f"{len(corpus.entries)} artifacts across {len(args.categories)} category/categories",
        manifest=relative(manifest),
    )
    pending = [entry["path"] for entry in corpus.entries if entry["note"].startswith("reason") or "pending" in entry["path"]]
    if pending:
        report.pending("delegated categories", ", ".join(sorted(pending)))


def check(out_dir: pathlib.Path, report: Report) -> None:
    manifest_path = out_dir / "manifest.json"
    if not manifest_path.is_file():
        report.fail("determinism", f"missing manifest: {relative(manifest_path)}")
        return
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    params = manifest.get("build_params", {})
    with tempfile.TemporaryDirectory(prefix="verify-fixtures-") as temp:
        rebuild_dir = pathlib.Path(temp)
        fake = argparse.Namespace(
            categories=params.get("categories", DEFAULT_CATEGORIES),
            malformed_count=params.get("malformed_count", 120),
            envelope_pages=params.get("envelope_pages", 2000),
            envelope_mb=params.get("envelope_mb", 0),
        )
        inner = Report("fixture rebuild")
        build(rebuild_dir, fake, inner)
        expected = {entry["path"]: entry["sha256"] for entry in manifest["artifacts"]}
        # Recompute hashes from the rebuilt directory (the inner report
        # stores only a summary, not the per-artifact hashes).
        actual: dict[str, str] = {}
        for entry in sorted(rebuild_dir.glob("*")):
            if entry.is_file() and entry.name != "manifest.json":
                actual[entry.name] = sha256_file(entry)
        missing = sorted(set(expected) - set(actual))
        extra = sorted(set(actual) - set(expected))
        changed = sorted(
            name for name in expected.keys() & actual.keys() if expected[name] != actual[name]
        )
        deterministic = not (missing or extra or changed)
        report.check(
            "determinism",
            deterministic,
            f"{len(expected)} hashes compared"
            + (f"; missing={missing} extra={extra} changed={changed}" if not deterministic else ""),
            missing=missing,
            extra=extra,
            changed=changed,
        )


def clean(out_dir: pathlib.Path, report: Report) -> None:
    manifest_path = out_dir / "manifest.json"
    if not manifest_path.is_file():
        report.fail("clean", f"missing manifest: {relative(manifest_path)}")
        return
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    removed = 0
    for entry in manifest["artifacts"]:
        path = out_dir / entry["path"]
        resolved = path.resolve()
        try:
            resolved.relative_to(out_dir.resolve())
        except ValueError:
            report.fail("clean", f"refusing path outside output dir: {entry['path']}")
            continue
        if path.is_file():
            path.unlink()
            removed += 1
    manifest_path.unlink()
    try:
        out_dir.rmdir()
    except OSError:
        pass
    report.ok("clean", f"removed {removed} artifacts")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    build_parser = sub.add_parser("build", help="generate the corpus into --out")
    build_parser.add_argument("--out", required=True, help="output directory (temp/output dir)")
    build_parser.add_argument(
        "--categories",
        default=",".join(DEFAULT_CATEGORIES),
        help=f"comma-separated categories; 'all' enables envelope (default: {','.join(DEFAULT_CATEGORIES)})",
    )
    build_parser.add_argument("--malformed-count", type=int, default=120)
    build_parser.add_argument("--envelope-pages", type=int, default=2000)
    build_parser.add_argument("--envelope-mb", type=int, default=0)
    build_parser.add_argument("--report-json", default=None)

    check_parser = sub.add_parser("check", help="rebuild into a temp dir and compare hashes")
    check_parser.add_argument("--out", required=True)
    check_parser.add_argument("--report-json", default=None)

    clean_parser = sub.add_parser("clean", help="remove generated artifacts")
    clean_parser.add_argument("--out", required=True)
    clean_parser.add_argument("--report-json", default=None)

    args = parser.parse_args(argv)
    report_title = f"fixtures {args.command}"
    report = Report(report_title)
    out_dir = pathlib.Path(args.out)
    if args.command == "build":
        requested = [item.strip() for item in args.categories.split(",") if item.strip()]
        args.categories = ALL_CATEGORIES if requested == ["all"] else requested
        unknown = sorted(set(args.categories) - set(ALL_CATEGORIES))
        if unknown:
            report.fail("categories", f"unknown categories: {unknown}")
            return report.finish(args.report_json)
        build(out_dir, args, report)
    elif args.command == "check":
        check(out_dir, report)
    elif args.command == "clean":
        clean(out_dir, report)
    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
