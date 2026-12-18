#!/usr/bin/env python3
"""Corpus-tested conversion fidelity harness.

Builds the generated acceptance corpus, runs the real `mpdfu convert`
binary for every target format, reopens/parses the outputs, and reports
measured thresholds per document. Nothing is faked: a failing threshold is a
FAIL line with the measured value, and an unavailable independent checker is
a PENDING line with the exact blocker.

Usage:
    python tools/verify/convert/fidelity.py --out <DIR> [--mpdfu PATH]
        [--quick] [--ocr] [--self-test] [--report-json PATH]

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


def docx_styles_defined(path: pathlib.Path) -> bool:
    """True when ListParagraph resolves to a real style, not implicit Normal."""
    try:
        with zipfile.ZipFile(path) as archive:
            names = set(archive.namelist())
            if "word/styles.xml" not in names or "word/_rels/document.xml.rels" not in names:
                return False
            content_types = archive.read("[Content_Types].xml").decode("utf-8", "replace")
            rels = archive.read("word/_rels/document.xml.rels").decode("utf-8", "replace")
            styles = archive.read("word/styles.xml").decode("utf-8", "replace")
    except (OSError, KeyError, ValueError):
        return False
    return (
        "/word/styles.xml" in content_types
        and "relationships/styles" in rels
        and 'w:styleId="ListParagraph"' in styles
        and 'w:val="List Paragraph"' in styles
    )


def decode_rtf_unicode(text: str) -> str:
    """Resolve RTF ``\\uN?`` escapes so non-ASCII checks read real text."""
    def replace(match: re.Match[str]) -> str:
        value = int(match.group(1))
        if value < 0:
            value += 0x10000
        return chr(value)

    return re.sub(r"\\u(-?\d+)\s*\?", replace, text)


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


def png_info(path: pathlib.Path) -> tuple[int, int, float, float]:
    """Return width, height, ink ratio and edge ratio for an 8-bit PNG.

    The edge ratio counts pixels whose luminance differs from the pixel to
    their left by at least 48/255. A blank or flat page scores zero even when
    it has the correct dimensions, so the rubric can fail low-effort output.
    """
    data = path.read_bytes()
    if not data.startswith(b"\x89PNG\r\n\x1a\n"):
        return (0, 0, 0.0, 0.0)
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
        return (width, height, 0.0, 0.0)
    channels = 3 if color == 2 else 4
    raw = zlib.decompress(bytes(idat))
    stride = width * channels
    previous = bytearray(stride)
    dark = 0
    edges = 0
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
        prior_luma = None
        for x in range(0, stride, channels):
            pixel = line[x:x + 3]
            if max(pixel) < 128:
                dark += 1
            luma = (int(pixel[0]) * 299 + int(pixel[1]) * 587 + int(pixel[2]) * 114) // 1000
            if prior_luma is not None and abs(luma - prior_luma) >= 48:
                edges += 1
            prior_luma = luma
            pixels += 1
        previous = line
    return width, height, dark / max(pixels, 1), edges / max(pixels, 1)


def image_score(paths: list[pathlib.Path], minimum_width: int) -> tuple[float, list[str]]:
    """Legibility rubric 0..5 tied to source resolution and edge fidelity.

    `minimum_width` is derived from the source MediaBox at the requested DPI,
    not a fixed constant. Full credit needs both the expected resolution and
    real edge detail; a blank, flat or half-resolution page cannot score 4/5.
    """
    details = []
    score = 0.0
    for path in paths:
        width, height, dark, edges = png_info(path)
        ratio = width / minimum_width if minimum_width else 0.0
        if ratio >= 0.95 and height >= 40 and 0.0005 <= dark <= 0.95 and edges >= 0.002:
            score += 5.0
        elif ratio >= 0.95 and 0.0002 <= dark <= 0.95 and edges >= 0.0005:
            score += 4.0
        elif ratio >= 0.5 and dark > 0.0 and edges > 0.0:
            score += 2.0
        details.append(
            f"{path.name}:{width}x{height}:res={ratio:.2f}:ink={dark:.3f}:edges={edges:.3f}"
        )
    return score / max(len(paths), 1), details


def expected_image_width(source: pathlib.Path, dpi: int) -> int:
    """Expected rendered width from the source MediaBox (points) at `dpi`."""
    match = re.search(rb"/MediaBox\s*\[\s*[\d.]+\s+[\d.]+\s+([\d.]+)", source.read_bytes())
    if match is None:
        return 0
    try:
        return max(1, round(float(match.group(1)) * dpi / 72.0))
    except ValueError:
        return 0


def pdfa_checks(path: pathlib.Path, profile: str) -> dict[str, object]:
    data = path.read_bytes()
    xmp = data.decode("latin-1", "replace")
    part = {"pdfa-2b": "2", "pdfa-1b": "1", "pdfa-3b": "3"}[profile]
    header = data.startswith(b"%PDF-")
    version_ok = data.startswith(b"%PDF-1.4") if profile == "pdfa-1b" else data.startswith(b"%PDF-")
    # A-1b forbids xref streams; the classic trailer must carry the ID there.
    xref_stream = bool(re.search(rb"/Type\s*/XRef\b", data))
    has_id = bool(re.search(rb"/ID\s*\[\s*[<(]", data))
    checks: dict[str, object] = {
        "pdf_header": header,
        "header_version": version_ok,
        "no_xref_stream": profile != "pdfa-1b" or not xref_stream,
        "trailer_id": has_id,
        "output_intent": "/OutputIntent" in xmp and "/DestOutputProfile" in xmp,
        "xmp_part": bool(re.search(rf"<pdfaid:part>\s*{part}\s*</pdfaid:part>", xmp)),
        "xmp_conformance": "<pdfaid:conformance>B</pdfaid:conformance>" in xmp,
        "metadata": bool(re.search(r"/Type\s*/Metadata", xmp)),
    }
    return checks


def parse_checker_json(text: str) -> dict[str, object]:
    """Parse a real veraPDF JSON report into a small, explicit result.

    veraPDF does not emit ``"violation"`` or ``"failedCheck"`` keys: it reports
    ``compliant``, ``jobEndStatus`` and ``ruleSummaries[].ruleStatus``
    (``FAILED``), plus ``failedRules``/``failedChecks`` counters. Any of those
    is authoritative; a text regex silently scored failing reports as zero.
    """
    try:
        payload = json.loads(text)
    except (ValueError, TypeError):
        return {"parsed": False, "error": "checker did not emit valid JSON"}
    report = payload.get("report") if isinstance(payload, dict) else None
    if not isinstance(report, dict):
        return {"parsed": False, "error": "checker JSON has no report object"}
    jobs = report.get("jobs")
    if not isinstance(jobs, list) or not jobs:
        return {"parsed": False, "error": "checker JSON has no jobs"}
    compliant = True
    failed_rules = 0
    failed_checks = 0
    statuses: list[str] = []
    profiles: list[str] = []
    failed_clauses: list[str] = []
    for job in jobs:
        if not isinstance(job, dict):
            return {"parsed": False, "error": "invalid checker job entry"}
        for result in job.get("validationResult", []):
            if not isinstance(result, dict):
                continue
            compliant = compliant and bool(result.get("compliant"))
            statuses.append(str(result.get("jobEndStatus", "")))
            profiles.append(str(result.get("profileName", "")))
            details = result.get("details") or {}
            failed_rules += int(details.get("failedRules", 0) or 0)
            failed_checks += int(details.get("failedChecks", 0) or 0)
            for summary in details.get("ruleSummaries", []):
                if not isinstance(summary, dict):
                    continue
                if str(summary.get("ruleStatus", "")).upper() == "FAILED":
                    failed_clauses.append(
                        f"{summary.get('specification', '')} "
                        f"{summary.get('clause', '')}#{summary.get('testNumber', '')}"
                    )
    summary = report.get("batchSummary") or {}
    validation = summary.get("validationSummary") or {}
    failed_jobs = int(validation.get("failedJobCount", 0) or 0)
    failed_parsing = int(summary.get("failedParsingJobs", 0) or 0)
    exceptions = int(summary.get("veraExceptions", 0) or 0)
    return {
        "parsed": True,
        "compliant": compliant,
        "job_end": "normal" if statuses and all(s == "normal" for s in statuses)
        else ",".join(sorted(set(statuses))),
        "profile": ", ".join(ordered_unique(profiles)),
        "violations": failed_rules,
        "failed_checks": failed_checks,
        "failed_clauses": failed_clauses[:12],
        "failed_jobs": failed_jobs,
        "failed_parsing": failed_parsing,
        "exceptions": exceptions,
    }


def ordered_unique(items: list[str]) -> list[str]:
    seen: set[str] = set()
    out: list[str] = []
    for item in items:
        if item not in seen:
            seen.add(item)
            out.append(item)
    return out


def checker_passes(check: dict[str, object] | None) -> bool:
    """True only for a clean, parsed checker run with zero failed rules."""
    return bool(
        check
        and check.get("available")
        and not check.get("error")
        and check.get("parsed")
        and check.get("compliant")
        and check.get("violations") == 0
        and check.get("failed_checks") == 0
        and check.get("failed_jobs") == 0
        and check.get("failed_parsing") == 0
        and check.get("exceptions") == 0
        and check.get("job_end") == "normal"
        and check.get("exit") == 0
    )


def checker_result(
    binary: str, path: pathlib.Path, archive: pathlib.Path | None = None
) -> dict[str, object] | None:
    checker = shutil.which("verapdf")
    if not checker:
        return None
    try:
        proc = subprocess.run(
            [checker, "--format", "json", str(path)],
            capture_output=True, text=True, timeout=180.0, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"available": True, "error": str(exc)}
    version = "unknown"
    try:
        probe = subprocess.run(
            [checker, "--version"], capture_output=True, text=True, timeout=30.0, check=False
        )
        match = re.search(r"veraPDF (\d+\.\d+\.\d+)", probe.stdout + probe.stderr, re.I)
        if match:
            version = match.group(1)
    except (OSError, subprocess.TimeoutExpired):
        pass
    result = parse_checker_json(proc.stdout)
    result.update({"available": True, "exit": proc.returncode, "version": version})
    if archive is not None:
        archive.parent.mkdir(parents=True, exist_ok=True)
        archive.write_text(proc.stdout, encoding="utf-8")
        result["report"] = str(archive.name)
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True)
    parser.add_argument("--mpdfu", default=default_cli_path())
    parser.add_argument("--quick", action="store_true", help="sample one document per category")
    parser.add_argument("--ocr", action="store_true", help="run scanned-page OCR checks")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="prove failing checker reports and low-fidelity images are detected",
    )
    parser.add_argument("--report-json")
    args = parser.parse_args(argv)
    out = pathlib.Path(args.out)
    if args.self_test:
        return run_self_test(args, out)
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
        text_outputs: dict[str, str] = {"txt": text}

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
                text_outputs[target] = extracted
                urls = EXTERNAL_URL_RE.findall(markup)
                report.check(
                    f"{document.name}:html-urls", not urls, f"external URLs: {len(urls)}"
                )
            elif target == "docx":
                extracted, styles = docx_text(path)
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                text_outputs[target] = extracted
                report.check(
                    f"{document.name}:docx:styles",
                    docx_styles_defined(path),
                    "ListParagraph style is declared and related (resolves instead of Normal)",
                )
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
                text_outputs[target] = extracted
                if document.table_rows:
                    structured = row_count >= document.table_rows and col_count >= document.table_cols
                    report.check(
                        f"{document.name}:xlsx-tables",
                        structured,
                        f"{row_count}x{col_count} cells vs {document.table_rows}x{document.table_cols}",
                    )
            elif target == "rtf":
                extracted = decode_rtf_unicode(read_text(path))
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                text_outputs[target] = extracted
            else:  # pptx
                extracted = pptx_text(path)
                value = recall([token.upper() for word in document.expected_words for token in WORD_RE.findall(word)], words(extracted))
                text_outputs[target] = extracted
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

        if document.winansi_phrases:
            missing: list[str] = []
            for target in TEXT_FORMATS:
                rendered = text_outputs.get(target, "")
                for phrase in document.winansi_phrases:
                    if phrase not in rendered:
                        missing.append(f"{target}:{phrase}")
            report.check(
                f"{document.name}:winansi-exact",
                not missing,
                f"{len(document.winansi_phrases)} phrases x {len(TEXT_FORMATS)} targets; "
                f"missing={missing[:4]}",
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
        minimum_width = expected_image_width(source, 110) or 400
        score, notes = image_score(images, minimum_width=minimum_width)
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

    # PDF/A profiles and an honest independent-checker result per profile.
    pdfa_source = corpus_dir / "sc-02.pdf"
    checker_results: dict[str, dict[str, object]] = {}
    checker_available = shutil.which("verapdf") is not None
    for profile in ("pdfa-2b", "pdfa-1b", "pdfa-3b"):
        path = outputs_dir / f"archive-{profile}.pdf"
        ok, payload, log = convert(
            args.mpdfu, "pdfa", pdfa_source, path, "--pdfa-profile", profile
        )
        flags = pdfa_checks(path, profile) if path.exists() else {}
        report.check(
            f"pdfa:{profile}:structure",
            ok and bool(flags) and all(flags.values()),
            f"flags={flags} exit={payload.get('exit_code')}",
        )
        if not path.exists():
            continue
        check = checker_result(args.mpdfu, path, outputs_dir / f"verapdf-{profile}.json")
        if check is None:
            continue
        checker_results[profile] = check
        report.add(
            f"pdfa:{profile}:independent-checker",
            PASS if checker_passes(check) else FAIL,
            f"version={check.get('version')} compliant={check.get('compliant')} "
            f"violations={check.get('violations')} failed_checks={check.get('failed_checks')} "
            f"exit={check.get('exit')} clauses={check.get('failed_clauses')}",
            **check,
        )
    if not checker_available:
        report.pending(
            "pdfa:independent-checker",
            "no independent PDF/A conformance checker is installed; structural metadata "
            "was verified but conformance is NOT claimed",
        )
    elif not checker_results:
        report.fail(
            "pdfa:independent-checker",
            "a checker is on PATH but no generated PDF/A output could be checked",
        )
    else:
        clean = all(checker_passes(check) for check in checker_results.values())
        report.add(
            "pdfa:independent-checker",
            PASS if clean else FAIL,
            "profiles=" + ", ".join(
                f"{name}:{'pass' if checker_passes(check) else 'fail'}"
                for name, check in sorted(checker_results.items())
            ),
            versions={name: check.get("version") for name, check in checker_results.items()},
        )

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
    report.check(
        "cli:output-equals-input",
        not ok and payload.get("exit_code") == 2 and same.read_bytes() == source.read_bytes(),
        f"exit={payload.get('exit_code')} input_intact={same.read_bytes() == source.read_bytes()}",
    )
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

    # Batch of 20 conversions split into three groups with genuinely
    # different page ranges (the batch verb applies one range per queue).
    groups = [
        ("A", "1", [f"sc-{number:02d}" for number in range(2, 9)]),
        ("B", "2", [f"mc-{number:02d}" for number in range(2, 7)]
         + ["tb-02", "tb-03"]),
        ("C", "1-2", [f"li-{number:02d}" for number in range(2, 7)]
         + ["tb-04"]),
    ]
    batch_out = outputs_dir / "batch"
    shutil.rmtree(batch_out, ignore_errors=True)
    batch_out.mkdir(exist_ok=True)
    batch_details: list[str] = []
    all_ok = True
    for group, page_range, names in groups:
        shutil.rmtree(batch_out, ignore_errors=True)
        batch_out.mkdir(exist_ok=True)
        listing = outputs_dir / f"batch-{group}-inputs.txt"
        listing.write_text(
            "\n".join(str(corpus_dir / f"{name}.pdf") for name in names) + "\n",
            encoding="utf-8",
        )
        batch_args = [
            "--json", "batch", "--operation", "convert",
            "--input-list", str(listing), "--arg", "txt", "--arg", "--pages",
            "--arg", page_range, "--arg", "{input}", "--out-dir", str(batch_out),
        ]
        batch = run_cli(args.mpdfu, batch_args, timeout=180.0)
        batch_payload = json_result(batch)
        written = sorted(batch_out.glob("*.txt"))
        texts = [read_text(path) for path in written]
        first = texts[0] if texts else ""
        if page_range == "1":
            content_ok = "PAGE1MARK" in first and "PAGE2MARK" not in first
        elif page_range == "2":
            content_ok = "PAGE2MARK" in first and "PAGE1MARK" not in first
        else:
            content_ok = "PAGE1MARK" in first and "PAGE2MARK" in first
            content_ok = content_ok and "PAGE3MARK" not in first
        good = batch.ok and bool(batch_payload.get("ok")) and content_ok and len(texts) >= len(names)
        all_ok = all_ok and good
        batch_details.append(
            f"{group}[pages={page_range},items={len(names)},outputs={len(texts)},content={content_ok}]"
        )
    report.check(
        "cli:batch-20-mixed",
        all_ok,
        "20 items in mixed ranges: " + " ".join(batch_details),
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
            expected = ["PAGE1MARK", "HELLO", "SCAN", "PAGE", "LOCAL", "OCR", "TEST"]
            value = recall(expected, words(text))
            report.check(
                "scanned:ocr:txt",
                ok and ok2 and ok3 and value >= 0.95,
                f"recall={value:.3f} gate=0.95 output={text[:120]!r} {log[:120]}",
            )
            if not args.quick:
                # The second OCR invocation is comparatively slow; keep the
                # CI --fast pass small and exercise DOCX OCR in the full run.
                ocr_docx = outputs_dir / "scan-01-ocr.docx"
                ok4, docx_payload, docx_log = convert(
                    args.mpdfu, "docx", image_pdf, ocr_docx, "--ocr", "--ocr-lang", "eng",
                    "--ocr-helper", helper, "--ocr-tessdata", tessdata,
                )
                docx_text_value = docx_text(ocr_docx)[0] if ocr_docx.exists() else ""
                docx_value = recall(expected, words(docx_text_value))
                report.check(
                    "scanned:ocr:docx",
                    ok2 and ok4 and docx_value >= 0.95,
                    f"recall={docx_value:.3f} gate=0.95 output={docx_text_value[:120]!r} "
                    f"exit={docx_payload.get('exit_code')} {docx_log[:120]}",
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


def write_png(path: pathlib.Path, width: int, height: int, *, blank: bool) -> None:
    """Write a small deterministic 8-bit RGB PNG for rubric self-tests."""
    import binascii

    def chunk(kind: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", binascii.crc32(kind + data) & 0xFFFFFFFF)
        )

    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for x in range(width):
            dark = (not blank) and (x // 8) % 2 == 0 and (y // 12) % 2 == 0
            value = 0 if dark else 255
            raw.extend((value, value, value))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def run_self_test(args: argparse.Namespace, out: pathlib.Path) -> int:
    """Prove the harness FAILS on bad checker results and bad images."""
    report = Report("convert-fidelity-self-test")
    self_dir = out / "self-test"
    self_dir.mkdir(parents=True, exist_ok=True)

    bad_json = json.dumps({
        "report": {
            "jobs": [{
                "validationResult": [{
                    "compliant": False,
                    "jobEndStatus": "normal",
                    "profileName": "PDF/A-2b validation profile",
                    "details": {
                        "failedRules": 2,
                        "failedChecks": 3,
                        "ruleSummaries": [{
                            "ruleStatus": "FAILED",
                            "specification": "ISO 19005-2:2011",
                            "clause": "6.1.3",
                            "testNumber": 1,
                        }],
                    },
                }],
            }],
            "batchSummary": {
                "validationSummary": {"failedJobCount": 0},
                "failedParsingJobs": 0,
                "veraExceptions": 0,
            },
        }
    })
    parsed = parse_checker_json(bad_json)
    report.check(
        "self-test:checker:real-json-fails",
        parsed.get("violations") == 2
        and parsed.get("compliant") is False
        and not checker_passes({**parsed, "available": True, "exit": 1}),
        f"parsed={parsed}",
    )
    good_json = bad_json.replace('"compliant": false', '"compliant": true')
    good_json = good_json.replace('"failedRules": 2', '"failedRules": 0')
    good_json = good_json.replace('"failedChecks": 3', '"failedChecks": 0')
    good_json = good_json.replace('"FAILED"', '"PASSED"')
    good = parse_checker_json(good_json)
    report.check(
        "self-test:checker:real-json-passes",
        checker_passes({**good, "available": True, "exit": 0, "version": "test"}),
        f"parsed={good}",
    )

    if shutil.which("verapdf") is None:
        report.pending(
            "self-test:checker:nonconforming-pdf",
            "no independent checker on PATH; cannot demonstrate real FAIL detection",
        )
    else:
        document = build_corpus()[0]
        bad_pdf = self_dir / "nonconforming.pdf"
        bad_pdf.write_bytes(build_pdf(document))
        check = checker_result(args.mpdfu, bad_pdf, self_dir / "nonconforming-verapdf.json")
        report.check(
            "self-test:checker:nonconforming-pdf",
            check is not None and not checker_passes(check) and bool(check.get("violations")),
            f"version={check.get('version') if check else None} "
            f"compliant={check.get('compliant') if check else None} "
            f"violations={check.get('violations') if check else None}",
        )

    write_png(self_dir / "blank.png", 935, 1000, blank=True)
    write_png(self_dir / "tiny.png", 200, 40, blank=False)
    write_png(self_dir / "good.png", 935, 1000, blank=False)
    blank_score, _ = image_score([self_dir / "blank.png"], minimum_width=935)
    tiny_score, _ = image_score([self_dir / "tiny.png"], minimum_width=935)
    good_score, _ = image_score([self_dir / "good.png"], minimum_width=935)
    report.check(
        "self-test:image:failure-cases",
        blank_score < 4.0 and tiny_score < 4.0 and good_score >= 4.0,
        f"blank={blank_score:.2f} tiny={tiny_score:.2f} good={good_score:.2f}",
    )
    return report.finish(args.report_json)


def convert_built(binary: str, verb: str, *args: str) -> tuple[bool, dict, str]:
    result = run_cli(binary, ["--json", verb, *args], timeout=180.0)
    return result.ok, json_result(result), result.combined()


if __name__ == "__main__":
    raise SystemExit(main())
