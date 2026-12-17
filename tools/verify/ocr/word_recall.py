#!/usr/bin/env python3
"""Offline English word-recall harness for the OCR feature.

Builds a deterministic 50-page corpus of clean machine-printed English from
system fonts (no third-party documents), recognises it with the same local
helper and arguments the product uses, and reports word recall:

    recall = correctly recognised reference words / total reference words

A word is correct when its normalised text matches a reference token on the
same page (multiset match, case/punctuation-insensitive). The release gate is
>= 0.95 on the clean English corpus. Other languages are best-effort and are
not gated here.

Usage:
  python tools/verify/ocr/word_recall.py --out DIR [--threshold 0.95]
  python tools/verify/ocr/word_recall.py --out DIR --self-test

Set MPDFU_TESSERACT / TESSDATA_PREFIX (or put tesseract on PATH) before
running. Nothing in this harness uses the network.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import shutil
import subprocess
import sys
from collections import Counter
from pathlib import Path

FONTS = [
    r"C:\Windows\Fonts\arial.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
]

WORDS = (
    "the quick brown fox jumps over lazy dog while clean printed words are "
    "recognized correctly on this local offline page of plain English text "
    "searchable layers align with images and every sentence remains readable "
    "computer output produced deterministically from a fixed vocabulary"
).split()

PAGES = 50
LINES_PER_PAGE = 18
DPI = 300


def find_font() -> str:
    for candidate in FONTS:
        if Path(candidate).is_file():
            return candidate
    raise SystemExit("no system TrueType font found for corpus generation")


def find_helper() -> str:
    explicit = os.environ.get("MPDFU_TESSERACT")
    if explicit and Path(explicit).is_file():
        return explicit
    found = shutil.which("tesseract")
    if found:
        return found
    raise SystemExit("no local OCR helper found; set MPDFU_TESSERACT or add tesseract to PATH")


def normalise(word: str) -> str:
    return "".join(ch for ch in word.lower() if ch.isalnum())


def build_corpus(out: Path, degraded: bool) -> list[list[str]]:
    try:
        from PIL import Image, ImageDraw, ImageFont
    except ImportError as exc:  # pragma: no cover - CI installs Pillow
        raise SystemExit("Pillow is required to build the OCR corpus") from exc

    font = ImageFont.truetype(find_font(), 34 if not degraded else 12)
    rng = random.Random(16)
    pages: list[list[str]] = []
    for page in range(PAGES):
        lines: list[str] = []
        for _ in range(LINES_PER_PAGE):
            sentence = " ".join(rng.choice(WORDS) for _ in range(8))
            lines.append(sentence)
        pages.append([word for line in lines for word in normalise_split(line)])
        image = Image.new("RGB", (2550, 3300), "white")
        draw = ImageDraw.Draw(image)
        for index, line in enumerate(lines):
            draw.text((80, 120 + index * 170), line, fill="black", font=font)
        if degraded:
            # Simulate a poor scan: downsample to a third of the resolution
            # and scale back up, then add speckle noise.
            image = image.resize((850, 1100))
            image = image.resize((2550, 3300))
            noise = Image.new("RGB", image.size, "white")
            rng_noise = random.Random(page + 500)
            draw_noise = ImageDraw.Draw(noise)
            for _ in range(400):
                x = rng_noise.randrange(image.width)
                y = rng_noise.randrange(image.height)
                draw_noise.ellipse((x, y, x + 3, y + 3), fill="black")
            image = Image.blend(image, noise, 0.25)
        image.save(out / f"page-{page:03d}.png")
    return pages


def normalise_split(line: str) -> list[str]:
    return [normalise(word) for word in line.split() if normalise(word)]


def recognise(helper: str, image: Path, tessdata: str | None) -> list[str]:
    env = os.environ.copy()
    if tessdata:
        env["TESSDATA_PREFIX"] = tessdata
    command = [
        helper,
        str(image),
        "stdout",
        "-l",
        "eng",
        "--psm",
        "6",
        "tsv",
    ]
    completed = subprocess.run(command, capture_output=True, text=True, env=env, timeout=120)
    if completed.returncode != 0:
        raise SystemExit(f"OCR helper failed on {image.name}: {completed.stderr.strip()}")
    words: list[str] = []
    for line in completed.stdout.splitlines()[1:]:
        fields = line.split("\t")
        if len(fields) < 12 or fields[0] != "5":
            continue
        word = normalise(fields[-1])
        if word:
            words.append(word)
    return words


def recall(reference: list[list[str]], recognised: list[list[str]]) -> tuple[float, int, int]:
    total = 0
    correct = 0
    for expected, actual in zip(reference, recognised):
        available = Counter(actual)
        total += len(expected)
        for word in expected:
            if available.get(word, 0) > 0:
                available[word] -= 1
                correct += 1
    return (correct / total if total else 0.0), correct, total


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for the generated corpus")
    parser.add_argument("--threshold", type=float, default=0.95)
    parser.add_argument("--report-json", help="also write the result to this path")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="degrade the corpus and require a below-threshold failure",
    )
    args = parser.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    helper = find_helper()
    tessdata = os.environ.get("TESSDATA_PREFIX")
    reference = build_corpus(out, args.self_test)
    recognised = [recognise(helper, out / f"page-{index:03d}.png", tessdata) for index in range(PAGES)]
    value, correct, total = recall(reference, recognised)
    passed = value >= args.threshold
    result = {
        "helper": Path(helper).name,
        "pages": PAGES,
        "dpi": DPI,
        "reference_words": total,
        "correct_words": correct,
        "word_recall": round(value, 6),
        "threshold": args.threshold,
        "gate": "clean English only",
        "self_test": args.self_test,
        "pass": not passed if args.self_test else passed,
    }
    (out / "word-recall.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    if args.report_json:
        report = Path(args.report_json)
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    (out / "ocr-truth.json").write_text(json.dumps(reference) + "\n", encoding="utf-8")
    status = "PASS" if result["pass"] else "FAIL"
    print(f"{status}: word recall {value:.4f} ({correct}/{total}) on {PAGES} clean English pages")
    if args.self_test and passed:
        print("self-test expected a below-threshold result; the degraded corpus scored too high")
        return 1
    return 0 if result["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
