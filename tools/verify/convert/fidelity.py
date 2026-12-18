#!/usr/bin/env python3
"""Corpus-tested conversion fidelity harness.

Builds the generated acceptance corpus, runs the real `mpdfu convert`
binary for every target format, reopens/parses the outputs, and reports
measured thresholds per document. Nothing is faked: a failing threshold is a
FAIL line with the measured value, and an unavailable independent checker is
a PENDING line with the exact blocker.

Usage:
    python tools/verify/convert/fidelity.py --out <DIR> [--mpdfu PATH]
        [--quick] [--ocr] [--report-json PATH]

Requires Python 3.11+ and the standard library only.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import xml.etree.ElementTree as ET
import zipfile
import zlib

SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR.parent))
from corpus import Document, build_corpus, build_pdf  # noqa: E402
from verify_common import (  # noqa: E402
    FAIL, PENDING, PASS, REPO_ROOT, Report, default_cli_path, run_cli,
)

WORD_RE = re.compile(r"[A-Za-z0-9]+")
EXTERNAL_URL_RE = re.compile(
    r"(?:src|href|data|action)\s*=\s*[\"'](?!data:)[a-z][a-z0-9+.-]*:|"
    r"https?://|file://|//[^/\s\"']+\.[a-z]{2,}",
    re.IGNORECASE,
)
TEXT_FORMATS = ("txt", "html", "rtf", "docx", "xlsx", "pptx")
IMAGE_FORMATS = ("png", "jpg", "tiff")


def words(text: str) -> list[str]:
    return [match.group(0).upper() for match in WORD_RE.finditer(text)]


def recall(expected: list[str], actual: list[str]) -> float:
    if not expected:
        return 1.0
    pool = list(actual)
    found = 0
    for word in expected:
        if word in pool:
            pool.remove(word)
            found += 1
    return found / len(expected)


def page_order(expected_pages: int, text: str) -> bool:
    markers = [
        match.group(1)
        for match in re.finditer(r"PAGE(\d+)MARK", text, re.IGNORECASE)
    ]
    return markers == [str(number) for number in range(1, expected_pages + 1)]


def json_result(result) -> dict:
    try:
        payload = json.loads(result.stdout)
    except (ValueError, TypeError):
        return {}
    return payload if isinstance(payload, dict) else {}


def convert(binary: str, target: str, source: pathlib.Path, output: pathlib.Path,
            *extra: str, env: dict[str, str] | None = None) -> tuple[bool, dict, str]:
    args = ["--json", "convert", target, str(source), "--out", str(output), *extra]
    result = run_cli(binary, args, timeout=90.0, env=env)
    payload = json_result(result)
    return result.ok and bool(payload.get("ok")), payload, result.combined()


def read_text(path: pathlib.Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def docx_text(path: pathlib.Path) -> tuple[str, list[str]]:
    with zipfile.ZipFile(path) as archive:
        root = ET.fromstring(archive.read("word/document.xml"))
    namespace = {"w": "http://schemas.openxmlformats.org/wordprocessingml/2006/main"}
    texts = [node.text or "" for node in root.findall(".//w:t", namespace)]
    styles = [
        node.get(f"{{{namespace['w']}}}val") or ""
        for node in root.findall(".//w:pStyle", namespace)
    ]
    return " ".join(texts), styles


def xlsx_text(path: pathlib.Path) -> tuple[str, int, int]:
    with zipfile.ZipFile(path) as archive:
        root = ET.fromstring(archive.read("xl/worksheets/sheet1.xml"))
    namespace = {"s": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}
    rows = root.findall(".//s:row", namespace)
    cells = rows and max(len(row.findall("s:c", namespace)) for row in rows) or 0
    texts = [node.text or "" for node in root.findall(".//s:t", namespace)]
    return " ".join(texts), len(rows), cells


def pptx_text(path: pathlib.Path) -> str:
    with zipfile.ZipFile(path) as archive:
        slides = sorted(
            name for name in archive.namelist()
            if re.fullmatch(r"ppt/slides/slide\d+\.xml", name)
        )
        chunks = []
        for name in slides:
            root = ET.fromstring(archive.read(name))
            chunks.extend(node.text or "" for node in root.iter() if node.tag.endswith("}t"))
    return " ".join(chunks)


def png_info(path: pathlib.Path) -> tuple[int, int, float]:
    """Return width, height and dark-pixel ratio for an 8-bit RGB/RGBA PNG."""
    data = path.read_bytes()
    if not data.startswith(b"\x89PNG\r\n\x1a\n"):
        return (0, 0, 0.0)
    width, height, depth, color = 0, 0, 0, 0
    idat = bytearray()
    position = 8
    while position + 8 <= len(data):
        length = struct.unpack(">I", data[position:position + 4])[0]
        kind = data[position + 4:position + 8]
        chunk = data[position + 8:position + 8 + length]
        if kind == b"IHDR":
            width, height, depth, color = struct.unpack(">IIBB", chunk[:10])
        elif kind == b"IDAT":
            idat.extend(chunk)
        elif kind == b"IEND":
            break
        position += length + 12
    if depth != 8 or color not in (2, 6) or width == 0 or height == 0:
        return (width, height, 0.0)
    channels = 3 if color == 2 else 4
    raw = zlib.decompress(bytes(idat))
    stride = width * channels
    previous = bytearray(stride)
    dark = 0
    pixels = 0
    offset = 0
    for _ in range(height):
        filter_type = raw[offset]
        line = bytearray(raw[offset + 1:offset + 1 + stride])
        offset += stride + 1
        for index in range(stride):
            left = line[index - channels] if index >= channels else 0
            above = previous[index]
            upper_left = previous[index - channels] if index >= channels else 0
            if filter_type == 1:
                line[index] = (line[index] + left) & 0xFF
            elif filter_type == 2:
                line[index] = (line[index] + above) & 0xFF
            elif filter_type == 3:
                line[index] = (line[index] + ((left + above) // 2)) & 0xFF
            elif filter_type == 4:
                estimate = left + above - upper_left
                distances = (
                    abs(estimate - left), abs(estimate - above), abs(estimate - upper_left)
                )
                predictor = (left, above, upper_left)[distances.index(min(distances))]
                line[index] = (line[index] + predictor) & 0xFF
        for x in range(0, stride, channels):
            if max(line[x:x + 3]) < 128:
                dark += 1
            pixels += 1
        previous = line
    return width, height, dark / max(pixels, 1)


def image_score(paths: list[pathlib.Path], minimum_width: int) -> tuple[float, list[str]]:
    """Legibility rubric 0..5 based on source-resolution coverage and ink."""
    details = []
    score = 0.0
    for path in paths:
        width, height, dark = png_info(path)
        if width >= minimum_width and height >= 40 and 0.0005 <= dark <= 0.95:
            score += 5.0
        elif width >= minimum_width // 2 and dark >= 0.0002:
            score += 4.0
        elif width > 0 and dark > 0.0:
            score += 2.0
        details.append(f"{path.name}:{width}x{height}:ink={dark:.3f}")
    return score / max(len(paths), 1), details


def pdfa_checks(path: pathlib.Path, profile: str) -> dict[str, object]:
    data = path.read_bytes()
    xmp = data.decode("latin-1", "replace")
    part = {"pdfa-2b": "2", "pdfa-1b": "1", "pdfa-3b": "3"}[profile]
    return {
        "pdf_header": data.startswith(b"%PDF-"),
        "output_intent": "/OutputIntent" in xmp and "/DestOutputProfile" in xmp,
        "xmp_part": bool(re.search(rf"<pdfaid:part>\s*{part}\s*</pdfaid:part>", xmp)),
        "xmp_conformance": "<pdfaid:conformance>B</pdfaid:conformance>" in xmp,
        "metadata": bool(re.search(r"/Type\s*/Metadata", xmp)),
    }


def checker_result(binary: str, path: pathlib.Path) -> dict[str, object] | None:
    checker = shutil.which("verapdf")
    if not checker:
        return None
    try:
        proc = subprocess.run(
            [checker, "--format", "json", str(path)],
            capture_output=True, text=True, timeout=120.0, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"available": True, "error": str(exc)}
    payload = {}
    for candidate in [proc.stdout, path.with_suffix(".json").read_text(errors="replace")
                      if path.with_suffix(".json").exists() else ""]:
        try:
            parsed = json.loads(candidate)
        except ValueError:
            continue
        if isinstance(parsed, dict):
            payload = parsed
            break
    text = json.dumps(payload) if payload else proc.stdout + proc.stderr
    violations = len(re.findall(r'"violation"|"failedCheck"', text, re.I))
    return {"available": True, "exit": proc.returncode, "violations": violations}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True)
    parser.add_argument("--mpdfu", default=default_cli_path())
    parser.add_argument("--quick", action="store_true", help="sample one document per category")
    parser.add_argument("--ocr", action="store_true", help="run scanned-page OCR checks")
    parser.add_argument("--report-json")
    args = parser.parse_args(argv)
    out = pathlib.Path(args.out)
    corpus_dir = out / "corpus"
    outputs_dir = out / "outputs"
    shutil.rmtree(outputs_dir, ignore_errors=True)
    corpus_dir.mkdir(parents=True, exist_ok=True)
    outputs_dir.mkdir(parents=True, exist_ok=True)

    report = Report("convert-fidelity")
    documents: list[Document] = build_corpus()
    for document in documents:
        (corpus_dir / f"{document.name}.pdf").write_bytes(build_pdf(document))
    manifest = {
        "version": 1,
        "documents": [document.as_dict() for document in documents],
        "thresholds": {
            "page_order": 1.0,
            "word_recall": 0.99,
            "image_rubric": 4.0,
            "simple_table_structure": 0.90,
            "html_external_urls": 0,
        },
    }
    (corpus_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    report.check("corpus_size", len(documents) >= 30, f"{len(documents)} generated PDFs")
    report.check(
        "corpus_categories",
        len({document.category for document in documents}) >= 6,
        ", ".join(sorted({document.category for document in documents})),
    )

    selected = documents
    if args.quick:
        seen: set[str] = set()
        selected = []
        for document in documents:
            if document.category not in seen:
                seen.add(document.category)
                selected.append(document)
    per_document: list[dict[str, object]] = []

    for document in selected:
        source = corpus_dir / f"{document.name}.pdf"
        prefix = outputs_dir / document.name
        record: dict[str, object] = {
            "name": document.name,
            "category": document.category,
            "pages": len(document.pages),
            "expected_words": len(document.expected_words),
        }
        detail: dict[str, float | bool] = {}
        ok, payload, log = convert(args.mpdfu, "txt", source, prefix.with_suffix(".txt"))
        text = read_text(prefix.with_suffix(".txt")) if prefix.with_suffix(".txt").exists() else ""
        txt_recall = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(text))
        txt_order = page_order(len(document.pages), text)
        record["txt_recall"] = round(txt_recall, 4)
        record["txt_page_order"] = txt_order
        report.check(
            f"{document.name}:txt",
            ok and txt_recall >= 0.99 and txt_order,
            f"recall={txt_recall:.3f} page_order={txt_order} exit={payload.get('exit_code')} {log[:160]}",
        )
        detail["txt"] = txt_recall

        for target in TEXT_FORMATS[1:]:
            path = outputs_dir / f"{document.name}.{target}"
            ok, payload, log = convert(args.mpdfu, target, source, path)
            if not ok or not path.exists():
                report.fail(
                    f"{document.name}:{target}",
                    f"conversion failed: exit={payload.get('exit_code')} {log[:160]}",
                )
                record[target] = 0.0
                detail[target] = 0.0
                continue
            if target == "html":
                markup = read_text(path)
                extracted = " ".join(re.sub(r"<[^>]+>", " ", markup).split())
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                urls = EXTERNAL_URL_RE.findall(markup)
                report.check(
                    f"{document.name}:html-urls", not urls, f"external URLs: {len(urls)}"
                )
            elif target == "docx":
                extracted, styles = docx_text(path)
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                if document.list_lines:
                    listed = styles.count("ListParagraph")
                    report.check(
                        f"{document.name}:docx-lists",
                        listed >= document.list_lines,
                        f"{listed}/{document.list_lines} list paragraphs",
                    )
            elif target == "xlsx":
                extracted, row_count, col_count = xlsx_text(path)
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                if document.table_rows:
                    structured = row_count >= document.table_rows and col_count >= document.table_cols
                    report.check(
                        f"{document.name}:xlsx-tables",
                        structured,
                        f"{row_count}x{col_count} cells vs {document.table_rows}x{document.table_cols}",
                    )
            elif target == "rtf":
                extracted = read_text(path)
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
            else:  # pptx
                extracted = pptx_text(path)
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                report.check(
                    f"{document.name}:pptx-pages",
                    page_order(len(document.pages), extracted),
                    f"slides encode page order",
                )
            record[target] = round(value, 4)
            detail[target] = value
            report.check(
                f"{document.name}:{target}:recall",
                value >= 0.99,
                f"word recall {value:.3f}",
            )

        if args.quick and document.category not in {"embedded-images", "scanned"}:
            per_document.append(record)
            continue

        image_dir = outputs_dir / f"{document.name}-png"
        image_dir.mkdir(exist_ok=True)
        ok, payload, log = convert(
            args.mpdfu, "png", source, image_dir / "page.png", "--dpi", "110"
        )
        images = sorted(image_dir.glob("page-page-*.png")) or [image_dir / "page.png"]
        score, notes = image_score(images, minimum_width=400)
        record["image_rubric"] = round(score, 2)
        report.check(
            f"{document.name}:png:rubric",
            ok and score >= 4.0,
            f"rubric {score:.2f}/5 ({'; '.join(notes[:2])})",
        )
        for target in IMAGE_FORMATS[1:]:
            path = outputs_dir / f"{document.name}.{target}"
            ok, payload, log = convert(args.mpdfu, target, source, path, "--dpi", "110")
            written = [
                pathlib.Path(item) for item in payload.get("outputs", [])
            ] or [path]
            signatures = [
                item.read_bytes()[:4] if item.is_file() else b"" for item in written
            ]
            if target == "jpg":
                valid = bool(signatures) and all(item.startswith(b"\xff\xd8") for item in signatures)
            else:
                valid = bool(signatures) and all(
                    item.startswith((b"II*\x00", b"MM\x00*")) for item in signatures
                )
            report.check(
                f"{document.name}:{target}:valid",
                ok and valid,
                f"files={len(written)} headers={[item.hex() for item in signatures[:2]]} "
                f"exit={payload.get('exit_code')}",
            )
        per_document.append(record)

    # Aggregate thresholds over every scored document.
    for target in (*TEXT_FORMATS, "png"):
        values = [
            float(record[target]) for record in per_document
            if isinstance(record.get(target), (int, float))
        ]
        if values:
            minimum = min(values)
            report.check(
                f"aggregate:{target}:word-recall",
                minimum >= 0.99,
                f"{len(values)} documents, min={minimum:.3f}",
            )
    scores = [
        float(record["image_rubric"]) for record in per_document
        if isinstance(record.get("image_rubric"), (int, float))
    ]
    if scores:
        report.check(
            "aggregate:image:rubric",
            min(scores) >= 4.0,
            f"{len(scores)} documents, min={min(scores):.2f}/5",
        )

    # PDF/A profiles and an honest independent-checker result.
    pdfa_source = corpus_dir / "sc-02.pdf"
    checker: dict[str, object] | None = None
    for profile, name in (("pdfa-2b", "pdfa-2b"), ("pdfa-1b", "pdfa-1b"), ("pdfa-3b", "pdfa-3b")):
        path = outputs_dir / f"archive-{name}.pdf"
        ok, payload, log = convert(
            args.mpdfu, "pdfa", pdfa_source, path, "--pdfa-profile", profile
        )
        flags = pdfa_checks(path, profile) if path.exists() else {}
        report.check(
            f"pdfa:{profile}:structure",
            ok and all(flags.values()),
            f"flags={flags} exit={payload.get('exit_code')}",
        )
        if profile == "pdfa-2b" and path.exists():
            checker = checker_result(args.mpdfu, path)
    if checker is None:
        report.pending(
            "pdfa:independent-checker",
            "no independent PDF/A conformance checker is installed; structural metadata "
            "was verified but conformance is NOT claimed",
        )
    elif checker.get("available") and "error" not in checker:
        report.add(
            "pdfa:independent-checker",
            PASS if checker.get("violations") == 0 else FAIL,
            f"violations={checker.get('violations')} exit={checker.get('exit')}",
            **checker,
        )
    else:
        report.pending("pdfa:independent-checker", str(checker.get("error", "checker failed")))

    # CLI contract: dry run, collision, overwrite, page selection, schema.
    schema = json.loads(
        (REPO_ROOT / "crates" / "mpdfu-cli" / "schemas" / "convert-result.json").read_text(
            encoding="utf-8"
        )
    )
    source = corpus_dir / "sc-02.pdf"
    dry = outputs_dir / "dry.docx"
    ok, payload, _ = convert(args.mpdfu, "docx", source, dry, "--dry-run")
    from verify_common import validate_json_schema  # noqa: PLC0415
    schema_errors = validate_json_schema(schema, payload.get("result")) if ok else ["no result"]
    report.check(
        "cli:dry-run",
        ok and not dry.exists() and not schema_errors,
        f"wrote={dry.exists()} schema_errors={schema_errors[:2]}",
    )
    first = outputs_dir / "collision.txt"
    first.write_text("existing output\n", encoding="utf-8")
    ok, payload, _ = convert(args.mpdfu, "txt", source, first)
    report.check(
        "cli:collision",
        not ok and first.read_text(encoding="utf-8") == "existing output\n",
        f"exit={payload.get('exit_code')}",
    )
    ok, payload, _ = convert(args.mpdfu, "txt", source, first, "--overwrite")
    report.check("cli:overwrite", ok and first.stat().st_size > 0, f"exit={payload.get('exit_code')}")
    same = outputs_dir / "same.pdf"
    shutil.copyfile(source, same)
    ok, payload, _ = convert(args.mpdfu, "txt", same, "--out", same)
    report.check("cli:output-equals-input", not ok, f"exit={payload.get('exit_code')}")
    ranged = outputs_dir / "ranged.txt"
    ok, payload, _ = convert(args.mpdfu, "txt", corpus_dir / "sc-04.pdf", ranged,
                             "--pages", "2-3")
    ranged_text = read_text(ranged) if ranged.exists() else ""
    report.check(
        "cli:page-range",
        ok and "PAGE1MARK" not in ranged_text and "PAGE2MARK" in ranged_text
        and "PAGE3MARK" in ranged_text and "PAGE4MARK" not in ranged_text,
        f"exit={payload.get('exit_code')}",
    )

    # Batch of 20 mixed page-range conversions.
    listing = outputs_dir / "batch-inputs.txt"
    listing.write_text(
        "\n".join(str(corpus_dir / f"sc-{number:02d}.pdf") for number in range(1, 9))
        + "\n"
        + "\n".join(str(corpus_dir / f"mc-{number:02d}.pdf") for number in range(1, 7))
        + "\n"
        + "\n".join(str(corpus_dir / f"li-{number:02d}.pdf") for number in range(1, 7))
        + "\n",
        encoding="utf-8",
    )
    batch_out = outputs_dir / "batch"
    shutil.rmtree(batch_out, ignore_errors=True)
    batch_out.mkdir(exist_ok=True)
    batch_args = [
        "--json", "batch", "--operation", "convert",
        "--input-list", str(listing), "--arg", "txt", "--arg", "--pages",
        "--arg", "1", "--arg", "{input}", "--out-dir", str(batch_out),
    ]
    batch = run_cli(args.mpdfu, batch_args, timeout=180.0)
    batch_payload = json_result(batch)
    report.check(
        "cli:batch-20-mixed",
        batch.ok and bool(batch_payload.get("ok")),
        f"exit={batch_payload.get('exit_code')} outputs={len(list(batch_out.glob('*.txt')))}",
    )

    # Scanned OCR path (explicit local helper env, no network).
    if args.ocr:
        helper = os.environ.get("MPDFU_TESSERACT")
        tessdata = os.environ.get("TESSDATA_PREFIX")
        if not helper or not tessdata or not pathlib.Path(helper).is_file():
            report.pending(
                "scanned:ocr",
                "MPDFU_TESSERACT/TESSDATA_PREFIX are not set to an installed local helper; "
                "OCR was not exercised",
            )
        else:
            source = corpus_dir / "scan-01.pdf"
            rendered = outputs_dir / "scan-01-ocr-png"
            rendered.mkdir(exist_ok=True)
            ok, _, _ = convert(args.mpdfu, "png", source, rendered / "page.png", "--dpi", "300")
            image = rendered / "page-page-001.png"
            if not image.exists():
                image = rendered / "page.png"
            image_pdf = outputs_dir / "scan-01-image-only.pdf"
            ok2, _, _ = convert_built(
                args.mpdfu, "image2pdf", str(image), "--out", str(image_pdf)
            )
            ocr_txt = outputs_dir / "scan-01-ocr.txt"
            ok3, payload, log = convert(
                args.mpdfu, "txt", image_pdf, ocr_txt, "--ocr", "--ocr-lang", "eng",
                "--ocr-helper", helper, "--ocr-tessdata", tessdata,
            )
            text = read_text(ocr_txt) if ocr_txt.exists() else ""
            value = recall(["PAGE1MARK", "HELLO", "SCAN", "PAGE", "LOCAL", "OCR", "TEST"], words(text))
            report.check(
                "scanned:ocr",
                ok and ok2 and ok3 and value >= 0.85,
                f"recall={value:.3f} output={text[:120]!r} {log[:120]}",
            )
    else:
        report.pending("scanned:ocr", "run with --ocr to exercise the local OCR helper")

    (out / "convert-results.json").write_text(
        json.dumps({"documents": per_document, "checks": report.checks}, indent=2) + "\n",
        encoding="utf-8",
    )
    with (out / "convert-fidelity.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(
            handle,
            fieldnames=["name", "category", "pages", "expected_words", "txt_recall",
                        "txt_page_order", *TEXT_FORMATS[1:], "image_rubric"],
        )
        writer.writeheader()
        for record in per_document:
            writer.writerow({key: record.get(key, "") for key in writer.fieldnames})
    report.metadata["corpus"] = "tools/verify/convert/corpus.py"
    report.metadata["documents"] = len(documents)
    report.metadata["evidence"] = "convert-results.json, convert-fidelity.csv"
    print(f"Per-document results: {out / 'convert-results.json'}")
    print(f"Fidelity table: {out / 'convert-fidelity.csv'}")
    return report.finish(args.report_json)


def convert_built(binary: str, verb: str, *args: str) -> tuple[bool, dict, str]:
    result = run_cli(binary, ["--json", verb, *args], timeout=180.0)
    return result.ok, json_result(result), result.combined()


if __name__ == "__main__":
    raise SystemExit(main())
