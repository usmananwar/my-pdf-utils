#!/usr/bin/env python3
"""Deterministic acceptance corpus for the conversion fidelity harness.

The corpus is generated from plain Python data with the standard library
only. Every PDF uses base-14 Helvetica text (or a synthetic Flate-compressed
RGB image) so the expected words are known exactly and no third-party
document, font or network resource is needed.

Usage:
    python tools/verify/convert/corpus.py build --out <DIR>

Requires Python 3.11+.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import zlib
from dataclasses import dataclass, field


@dataclass
class Page:
    """One generated PDF page."""

    lines: list[tuple[str, float, float]] = field(default_factory=list)
    image: tuple[int, int] | None = None


@dataclass
class Document:
    """One generated PDF and the ground truth used to score conversions."""

    name: str
    category: str
    pages: list[Page]
    expected_words: list[str]
    list_lines: int = 0
    table_rows: int = 0
    table_cols: int = 0
    scanned: bool = False
    image_pages: int = 0
    winansi_phrases: list[str] = field(default_factory=list)

    def as_dict(self) -> dict[str, object]:
        return {
            "name": self.name,
            "category": self.category,
            "pages": len(self.pages),
            "words": len(self.expected_words),
            "list_lines": self.list_lines,
            "table_rows": self.table_rows,
            "table_cols": self.table_cols,
            "scanned": self.scanned,
            "image_pages": self.image_pages,
            "winansi_phrases": self.winansi_phrases,
        }


WORDS = (
    "ALPHA BRAVO CHARLIE DELTA ECHO FOXTROT GOLF HOTEL INDIA JULIET "
    "KILO LIMA MIKE NOVEMBER OSCAR PAPA QUEBEC ROMEO SIERRA TANGO "
    "UNIFORM VICTOR WHISKEY XRAY YANKEE ZULU"
).split()


def _escape_bytes(text: str) -> bytes:
    """Encode a PDF literal string as WinAnsi (CP1252) bytes."""
    out = bytearray()
    for byte in text.encode("cp1252"):
        if byte in (0x5C, 0x28, 0x29):  # backslash, (, )
            out.append(0x5C)
        out.append(byte)
    return bytes(out)


def _text_stream(lines: list[tuple[str, float, float]], image: tuple[int, int] | None) -> bytes:
    parts: list[bytes] = []
    if image is not None:
        parts.append(b"q 260 0 0 130 170 430 cm /Im0 Do Q\n")
    for text, x, y in lines:
        parts.append(
            f"BT /F1 12 Tf 1 0 0 1 {x:.1f} {y:.1f} Tm (".encode("ascii")
            + _escape_bytes(text)
            + b") Tj ET\n"
        )
    return b"".join(parts)


def _image_bytes(width: int, height: int) -> bytes:
    """A deterministic black/white checkerboard encoded as Flate RGB."""
    row = bytes(component for x in range(width) for component in ((0, 0, 0) if (x // 8) % 2 else (255, 255, 255)))
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        shift = (y // 8) % 2
        if shift:
            inverted = bytes(255 - value for value in row)
            raw.extend(inverted)
        else:
            raw.extend(row)
    return zlib.compress(bytes(raw), 9)


def build_pdf(document: Document) -> bytes:
    """Serialise one document as a minimal, well-formed PDF 1.4 file."""
    objects: list[bytes] = []
    page_ids: list[int] = []
    # Reserve: 1 catalog, 2 pages, 3 font.
    objects.extend(
        [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [] /Count 0 >>",
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        ]
    )
    for page in document.pages:
        page_id = len(objects) + 1
        page_ids.append(page_id)
        content = _text_stream(page.lines, page.image)
        content_id = page_id + 1
        objects.append(
            (
                f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
                f"/Contents {content_id} 0 R /Resources << /Font << /F1 3 0 R >>"
                + (" /XObject << /Im0 0 0 R >>" if page.image else "")
                + " >> >>"
            ).encode("ascii")
        )
        objects.append(
            f"<< /Length {len(content)} >>\nstream\n".encode("ascii")
            + content
            + b"endstream"
        )
        if page.image:
            width, height = page.image
            data = _image_bytes(width, height)
            objects.append(
                (
                    f"<< /Type /XObject /Subtype /Image /Width {width} /Height {height} "
                    f"/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode "
                    f"/Length {len(data)} >>\nstream\n"
                ).encode("ascii")
                + data
                + b"endstream"
            )
            # Replace the placeholder XObject reference with the real id.
            objects[page_id - 1] = objects[page_id - 1].replace(
                b"/Im0 0 0 R", f"/Im0 {len(objects)} 0 R".encode("ascii")
            )
    kids = " ".join(f"{pid} 0 R" for pid in page_ids)
    objects[1] = (
        f"<< /Type /Pages /Kids [{kids}] /Count {len(page_ids)} >>"
    ).encode("ascii")

    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets: list[int] = []
    for index, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out.extend(f"{index} 0 obj\n".encode("ascii"))
        out.extend(body)
        out.extend(b"\nendobj\n")
    xref = len(out)
    out.extend(f"xref\n0 {len(objects) + 1}\n".encode("ascii"))
    out.extend(b"0000000000 65535 f \n")
    for offset in offsets:
        out.extend(f"{offset:010} 00000 n \n".encode("ascii"))
    out.extend(
        f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode(
            "ascii"
        )
    )
    return bytes(out)


def _words(lines: list[tuple[str, float, float]]) -> list[str]:
    return [word for text, _, _ in lines for word in text.split()]


def _single_column(index: int, pages: int) -> Document:
    all_pages = []
    expected: list[str] = []
    for number in range(1, pages + 1):
        lines = [(f"PAGE{number}MARK", 54.0, 730.0)]
        for row in range(6):
            word = WORDS[(index * 7 + number * 11 + row) % len(WORDS)]
            lines.append((f"{word} row {row + 1}", 54.0, 690.0 - row * 28.0))
        all_pages.append(Page(lines=lines))
        expected.extend(_words(lines))
    return Document(f"sc-{index:02d}", "single-column", all_pages, expected)


def _multi_column(index: int, pages: int) -> Document:
    all_pages = []
    expected: list[str] = []
    for number in range(1, pages + 1):
        lines = [(f"PAGE{number}MARK", 54.0, 730.0)]
        for row in range(5):
            left = WORDS[(index * 5 + number + row) % len(WORDS)]
            right = WORDS[(index * 5 + number + row + 9) % len(WORDS)]
            lines.append((f"{left} left {row + 1}", 54.0, 680.0 - row * 26.0))
            lines.append((f"{right} right {row + 1}", 330.0, 680.0 - row * 26.0))
        all_pages.append(Page(lines=lines))
        expected.extend(_words(lines))
    return Document(f"mc-{index:02d}", "multi-column", all_pages, expected)


def _lists(index: int, pages: int) -> Document:
    all_pages = []
    expected: list[str] = []
    list_lines = 0
    for number in range(1, pages + 1):
        lines = [(f"PAGE{number}MARK", 54.0, 730.0)]
        for row in range(6):
            marker = "-" if (row % 2 == 0) else f"{row + 1}."
            word = WORDS[(index * 3 + number * 2 + row) % len(WORDS)]
            lines.append((f"{marker} item {word}", 72.0, 690.0 - row * 28.0))
            list_lines += 1
        all_pages.append(Page(lines=lines))
        expected.extend(_words(lines))
    return Document(
        f"li-{index:02d}", "lists", all_pages, expected, list_lines=list_lines
    )


def _tables(index: int, pages: int) -> Document:
    all_pages = []
    expected: list[str] = []
    columns = 3
    rows = 4
    for number in range(1, pages + 1):
        lines = [(f"PAGE{number}MARK", 54.0, 740.0)]
        lines.append(("Name", 54.0, 700.0))
        lines.append(("Value", 220.0, 700.0))
        lines.append(("Note", 386.0, 700.0))
        for row in range(rows):
            for column in range(columns):
                word = WORDS[(index * 4 + number + row * 3 + column) % len(WORDS)]
                lines.append((word, 54.0 + column * 166.0, 664.0 - row * 30.0))
        all_pages.append(Page(lines=lines))
        expected.extend(_words(lines))
    return Document(
        f"tb-{index:02d}",
        "simple-tables",
        all_pages,
        expected,
        table_rows=rows + 1,
        table_cols=columns,
    )


def _images(index: int, pages: int) -> Document:
    all_pages = []
    expected: list[str] = []
    for number in range(1, pages + 1):
        lines = [
            (f"PAGE{number}MARK", 54.0, 730.0),
            (f"Diagram {number} follows", 54.0, 690.0),
        ]
        all_pages.append(Page(lines=lines, image=(160, 80)))
        expected.extend(_words(lines))
    return Document(
        f"im-{index:02d}", "embedded-images", all_pages, expected, image_pages=pages
    )


def _scanned(index: int) -> Document:
    lines = [
        ("PAGE1MARK", 54.0, 730.0),
        ("HELLO SCAN PAGE", 54.0, 680.0),
        ("LOCAL OCR TEST", 54.0, 640.0),
    ]
    return Document(
        f"scan-{index:02d}",
        "scanned",
        [Page(lines=lines)],
        _words(lines),
        scanned=True,
    )


def _winansi(index: int, pages: int) -> Document:
    """WinAnsi-encoded text that must survive every text target unchanged."""
    phrases = ["Café", "–", "—", "“quoted”", "€100", "naïve", "façade"]
    all_pages = []
    expected: list[str] = []
    for number in range(1, pages + 1):
        lines = [
            (f"PAGE{number}MARK", 54.0, 740.0),
            ("Café – résumé", 54.0, 700.0),
            ("“quoted” — text", 54.0, 660.0),
            ("€100 – €200", 54.0, 620.0),
            ("naïve façade", 54.0, 580.0),
        ]
        all_pages.append(Page(lines=lines))
        expected.extend(_words(lines))
    return Document(
        f"wa-{index:02d}",
        "winansi",
        all_pages,
        expected,
        winansi_phrases=phrases,
    )


def build_corpus() -> list[Document]:
    """Return the committed-acceptance corpus: 35 deterministic documents."""
    documents: list[Document] = []
    for index, pages in enumerate(range(1, 9), start=1):
        documents.append(_single_column(index, pages))
    for index, pages in enumerate(range(1, 7), start=1):
        documents.append(_multi_column(index, pages))
    for index, pages in enumerate(range(1, 7), start=1):
        documents.append(_lists(index, pages))
    for index, pages in enumerate(range(1, 6), start=1):
        documents.append(_tables(index, pages))
    for index, pages in enumerate(range(1, 5), start=1):
        documents.append(_images(index, pages))
    for index in range(1, 4):
        documents.append(_scanned(index))
    for index, pages in enumerate(range(1, 4), start=1):
        documents.append(_winansi(index, pages))
    return documents


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["build"])
    parser.add_argument("--out", required=True)
    args = parser.parse_args(argv)
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    documents = build_corpus()
    for document in documents:
        (out / f"{document.name}.pdf").write_bytes(build_pdf(document))
    manifest = {
        "version": 1,
        "description": "Generated conversion acceptance corpus (no third-party content)",
        "documents": [document.as_dict() for document in documents],
    }
    (out / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"Built {len(documents)} generated PDFs in {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
