#!/usr/bin/env python3
"""Security and reliability harnesses for the shared verification toolkit.

Usage (from the repository root, after ``cargo build --workspace``):

    python tools/verify/security_suite.py [--mpdfu target/debug/mpdfu] \
        [--fuzz-count 120] [--timeout 5] [--skip-cargo] \
        [--redacted-dir <DIR>] [--sentinel VALUE] \
        [--verify-command 'mpdfu verify'] [--extended] [--report-json <FILE>]

Harnesses
  * fuzz: run ``mpdfu inspect`` over the deterministic malformed corpus and
    require a typed exit outcome, no Rust panic marker and no timeout;
  * fault injection / temp cleanup: aggregate the existing runtime and engine
    test suites (atomic writes, permission failures, temp cleanup);
  * secret sentinel sweep: verify fixture password material never appears in
    CLI output and scan a caller-supplied output directory for sentinels;
  * redaction deep scan: scan raw bytes, Flate-decompressed streams and
    content-stream text of synthetic fixtures for sentinels (self-tested),
    with a hook for future feature-#12 output directories;
  * signature verification matrix: a real signature produced by the ``sign``
    verb (with an exported local trust anchor) must verify with exit 0;
    untrusted, corrupt, and unsigned cases must verify with exit 1.

Requires Python 3.11+ and the Python standard library only.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import pathlib
import re
import subprocess
import tempfile
import zlib
from typing import Any

from verify_common import (
    FAIL,
    PENDING,
    REPO_ROOT,
    Report,
    add_common_args,
    looks_like_panic,
    relative,
    run_cli,
    sha256_file,
)
from fixtures import build_malformed, build_pdf, stream_obj

STREAM_RE = re.compile(rb"stream\r?\n(.*?)\r?\nendstream", re.DOTALL)
LITERAL_RE = re.compile(rb"\((?:\\.|[^\\()])*\)")


def fuzz(report: Report, binary: str, count: int, timeout: float, extended: bool) -> None:
    with tempfile.TemporaryDirectory(prefix="verify-fuzz-") as temp:
        directory = pathlib.Path(temp)
        pdf = build_pdf({"title": "Fuzz Seed", "pages": [{"text": "Seed"}]})
        # Reuse the shared malformed builder by writing through a tiny Corpus.
        from fixtures import Corpus

        corpus = Corpus(
            directory,
            {
                "categories": ["malformed"],
                "malformed_count": count,
                "envelope_pages": 2000,
                "envelope_mb": 0,
                "seed": 20260101,
            },
        )
        build_malformed(corpus, count)
        distribution: dict[str, int] = {}
        failures: list[str] = []
        acceptable = {0, 3, 4, 5}
        worst = 0.0
        for entry in corpus.entries:
            path = directory / entry["path"]
            result = run_cli(binary, ["inspect", str(path)], timeout=timeout)
            worst = max(worst, result.elapsed_s)
            if result.timed_out:
                failures.append(f"{entry['path']}: timeout after {timeout}s")
            elif looks_like_panic(result):
                failures.append(f"{entry['path']}: panic marker")
            elif result.code not in acceptable:
                failures.append(f"{entry['path']}: unexpected exit {result.code}")
            else:
                distribution[str(result.code)] = distribution.get(str(result.code), 0) + 1
        report.check(
            "fuzz/malformed-corpus",
            not failures and sum(distribution.values()) == count,
            f"{count} inputs; exit distribution={distribution}; worst={worst:.2f}s; "
            f"limit={timeout}s" + (f"; failures={failures[:5]}" if failures else ""),
            distribution=distribution,
            worst_seconds=round(worst, 3),
            failures=failures[:10],
        )
        if not extended:
            report.pending(
                "fuzz/extended",
                "longer corpus and per-file 60s bound run in the nightly workflow",
            )


def fault_injection(report: Report, skip_cargo: bool, timeout: float) -> None:
    if skip_cargo:
        report.pending("fault-injection/aggregation", "cargo tests skipped (--skip-cargo)")
    else:
        ok = True
        tails: list[str] = []
        for package in ("mpdfu-runtime", "mpdfu-engine"):
            try:
                proc = subprocess.run(
                    ["cargo", "test", "--locked", "--offline", "-p", package],
                    cwd=str(REPO_ROOT),
                    capture_output=True,
                    timeout=timeout,
                    check=False,
                )
            except (OSError, subprocess.TimeoutExpired) as exc:
                ok = False
                tails.append(f"{package}: {exc}")
                continue
            if proc.returncode != 0:
                ok = False
            tail = proc.stderr.decode("utf-8", "replace").strip().splitlines()[-4:]
            tails.append(f"{package}: exit {proc.returncode} {' | '.join(tail)}")
        report.check("fault-injection/aggregation", ok, " ; ".join(tails))
    report.pending(
        "fault-injection/disk-full-permission-kill",
        "OS-level disk-full / rename-failure / kill-mid-operation injection is not "
        "portable in a stdlib script; atomic-write and temp-cleanup guarantees are "
        "covered by crates/mpdfu-runtime/tests/runtime_safety.rs",
    )


def _encrypted_bytes(password: str) -> bytes:
    """Build an RC4 fixture whose user password is the given sentinel value."""
    path = REPO_ROOT / "tools" / "fixtures" / "generate_fixtures.py"
    spec = importlib.util.spec_from_file_location("security_fixture_gen", path)
    if spec is None or spec.loader is None:  # pragma: no cover - defensive
        raise RuntimeError("cannot load tools/fixtures/generate_fixtures.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # Override after execution: the generator reads this module global when
    # deriving the standard security handler's /U value and file key.
    module.USER_PASSWORD = password
    trailer = (
        b" /ID [" + module.hex_string(module.FILE_ID) + b" " + module.hex_string(module.FILE_ID) + b"]"
    )
    data = module.assemble(
        module.encrypted_objects(), root_id=8, info_id=1, trailer_extra=trailer + b" /Encrypt 9 0 R"
    )
    return data


def secret_sweep(
    report: Report,
    binary: str,
    sentinel: str,
    extra_dir: pathlib.Path | None,
) -> None:
    with tempfile.TemporaryDirectory(prefix="verify-sentinel-") as temp:
        work = pathlib.Path(temp)
        encrypted = work / "secret.pdf"
        encrypted.write_bytes(_encrypted_bytes(sentinel))
        observations: list[str] = []
        for args in (
            ["inspect", str(encrypted)],
            ["inspect", str(encrypted), "--password", sentinel],
            ["inspect", str(encrypted), "--password", "wrong-sentinel"],
            ["--json", "inspect", str(encrypted), "--password", sentinel],
        ):
            result = run_cli(binary, args, timeout=20)
            if sentinel in result.stdout + result.stderr:
                observations.append(" ".join(args[:3]))
        report.check(
            "secret-sweep/cli-output",
            not observations,
            f"sentinel absent from stdout/stderr of {4} invocations"
            + (f"; leaked in {observations}" if observations else ""),
        )
        # Positive/negative detection self-test on files.
        positive = work / "positive.bin"
        positive.write_bytes(b"prefix " + sentinel.encode() + b" suffix")
        negative = work / "negative.bin"
        negative.write_bytes(b"nothing to see here")
        found = scan_paths_for_sentinels([positive], [sentinel])
        clean = scan_paths_for_sentinels([negative], [sentinel])
        report.check(
            "secret-sweep/scanner-self-test",
            bool(found) and not clean,
            f"positive hits={len(found)}, negative hits={len(clean)}",
        )
        if extra_dir is not None:
            hits = scan_paths_for_sentinels(
                [path for path in extra_dir.rglob("*") if path.is_file()], [sentinel]
            )
            report.check(
                "secret-sweep/output-dir",
                not hits,
                f"{len(hits)} hit(s) under {relative(extra_dir)}",
                hits=hits[:10],
            )
        else:
            report.pending("secret-sweep/output-dir", "no --out-dir supplied")


def scan_paths_for_sentinels(paths: list[pathlib.Path], sentinels: list[str]) -> list[str]:
    hits: list[str] = []
    needles = [value.encode("utf-8") for value in sentinels if value]
    for path in paths:
        try:
            data = path.read_bytes()
        except OSError:
            continue
        for needle in needles:
            if needle in data:
                hits.append(f"{relative(path)} contains {needle.decode('utf-8', 'replace')!r}")
    return hits


def deep_scan_bytes(data: bytes, sentinels: list[str]) -> list[str]:
    """Search raw bytes, decompressed streams and content-stream text."""
    needles = [value.encode("utf-8") for value in sentinels if value]
    hits: list[str] = []

    def search(label: str, blob: bytes) -> None:
        for needle in needles:
            if needle in blob:
                hits.append(f"{label}: {needle.decode('utf-8', 'replace')!r}")

    search("raw", data)
    for index, match in enumerate(STREAM_RE.finditer(data)):
        raw = match.group(1)
        search(f"stream[{index}]/raw", raw)
        try:
            decoded = zlib.decompress(raw)
        except zlib.error:
            try:
                decoded = zlib.decompressobj().decompress(raw)
            except zlib.error:
                continue
        search(f"stream[{index}]/decompressed", decoded)
        for literal in LITERAL_RE.findall(decoded):
            search(f"stream[{index}]/text", literal)
    return hits


def redaction_deep_scan(report: Report, sentinel: str, redacted_dir: pathlib.Path | None) -> None:
    with tempfile.TemporaryDirectory(prefix="verify-redaction-") as temp:
        work = pathlib.Path(temp)
        plain = work / "with-secret.pdf"
        plain.write_bytes(
            build_pdf({"title": "Redaction Scan", "pages": [{"text": sentinel}]})
        )
        compressed_body = b"BT /F1 12 Tf 20 20 Td (" + sentinel.encode() + b") Tj ET\n"
        compressed = work / "compressed-secret.pdf"
        compressed.write_bytes(
            b"%PDF-1.7\n1 0 obj\n<< /Length " + str(len(zlib.compress(compressed_body))).encode()
            + b" /Filter /FlateDecode >>\nstream\n" + zlib.compress(compressed_body)
            + b"\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n"
        )
        clean = work / "clean.pdf"
        clean.write_bytes(build_pdf({"title": "Clean", "pages": [{"text": "No secret here"}]}))
        plain_hits = deep_scan_bytes(plain.read_bytes(), [sentinel])
        compressed_hits = deep_scan_bytes(compressed.read_bytes(), [sentinel])
        clean_hits = deep_scan_bytes(clean.read_bytes(), [sentinel])
        report.check(
            "redaction/deep-scan-self-test",
            bool(plain_hits)
            and any("decompressed" in hit or "text" in hit for hit in compressed_hits)
            and not clean_hits,
            f"raw={len(plain_hits)}, compressed={len(compressed_hits)}, clean={len(clean_hits)}",
        )
        if redacted_dir is not None:
            hits: list[str] = []
            for path in sorted(redacted_dir.rglob("*")):
                if path.is_file():
                    hits.extend(deep_scan_bytes(path.read_bytes(), [sentinel]))
            report.check(
                "redaction/feature-outputs",
                not hits,
                f"{len(hits)} sentinel hit(s) in {relative(redacted_dir)}",
                hits=hits[:10],
            )
        else:
            report.pending(
                "redaction/feature-outputs",
                "feature #12 output directory not supplied; pass --redacted-dir when it lands",
            )


def signature_matrix(
    report: Report, binary: str, verify_command: str, grammar_path: pathlib.Path
) -> None:
    grammar = json.loads(grammar_path.read_text(encoding="utf-8"))
    implemented = {
        verb["verb"] for verb in grammar.get("verbs", []) if verb.get("implemented")
    }
    if "verify" not in implemented:
        report.pending(
            "signature/matrix",
            "the verify verb is not implemented; wire --verify-command "
            f"({verify_command!r}) once feature #19 lands and run valid.pdf -> 0, "
            "invalid.pdf -> 1, unsigned.pdf -> 1",
        )
        return
    with tempfile.TemporaryDirectory(prefix="verify-signature-") as temp:
        work = pathlib.Path(temp)
        unsigned = work / "unsigned.pdf"
        unsigned.write_bytes(build_pdf({}))
        keys = work / "keys"
        keys.mkdir()
        passphrase = "qa-signing-passphrase"
        valid = work / "valid.pdf"
        signed = run_cli(
            binary,
            [
                "sign", str(unsigned), "--generate-self-signed",
                "--subject-cn", "QA Signer", "--key-algorithm", "ecdsa-p256",
                "--keystore", str(keys), "--keystore-passphrase", passphrase,
                "--invisible", "--out", str(valid),
            ],
            timeout=60,
        )
        report.check(
            "signature/sign-real",
            signed.code == 0 and valid.is_file(),
            f"exit {signed.code}; output written={valid.is_file()}",
        )
        if signed.code != 0 or not valid.is_file():
            return
        report.check(
            "signature/sign-secret-absent",
            passphrase not in signed.stdout + signed.stderr,
            "the key-store passphrase must never appear in CLI output",
        )
        trust = work / "trust.pem"
        exported = run_cli(
            binary,
            [
                "sign", "--keystore", str(keys), "--keystore-passphrase", passphrase,
                "--export-certificate", "QA Signer", "--out", str(trust),
            ],
            timeout=30,
        )
        report.check(
            "signature/export-trust",
            exported.code == 0 and trust.is_file(),
            f"exit {exported.code}; trust anchor written={trust.is_file()}",
        )
        invalid = work / "invalid.pdf"
        invalid.write_bytes(build_pdf({"signature_invalid": True}))
        expectations = [
            (valid, 0, ["--trust", str(trust)]),
            (valid, 1, []),
            (invalid, 1, []),
            (unsigned, 1, []),
        ]
        results: list[str] = []
        for path, expected, extra in expectations:
            result = run_cli(binary, ["verify", str(path), *extra], timeout=30)
            label = f"{path.stem}{'-trusted' if extra else '-negative'}"
            results.append(f"{label}: {result.code} (expected {expected})")
            report.check(
                f"signature/{label}",
                result.code == expected,
                f"exit {result.code}, expected {expected}",
            )
        report.metadata["signature_details"] = results


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    add_common_args(parser)
    parser.add_argument("--fuzz-count", type=int, default=120)
    parser.add_argument("--timeout", type=float, default=5.0)
    parser.add_argument("--skip-cargo", action="store_true")
    parser.add_argument("--cargo-timeout", type=float, default=600.0)
    parser.add_argument("--extended", action="store_true")
    parser.add_argument("--redacted-dir", default=None)
    parser.add_argument("--sentinel", default="SENTINEL-FIXTURE-ONLY-7f3a")
    parser.add_argument("--verify-command", default="mpdfu verify")
    args = parser.parse_args(argv)

    report = Report("security suite")
    binary = pathlib.Path(args.mpdfu)
    if not binary.is_file():
        report.fail("binary", f"not found: {args.mpdfu}")
        return report.finish(args.report_json)
    report.metadata["binary"] = relative(args.mpdfu)
    report.metadata["fuzz_count"] = args.fuzz_count

    fuzz(report, str(binary), args.fuzz_count, args.timeout, args.extended)
    fault_injection(report, args.skip_cargo, args.cargo_timeout)
    secret_sweep(
        report,
        str(binary),
        args.sentinel,
        pathlib.Path(args.redacted_dir) if args.redacted_dir else None,
    )
    redaction_deep_scan(
        report,
        args.sentinel,
        pathlib.Path(args.redacted_dir) if args.redacted_dir else None,
    )
    signature_matrix(
        report,
        str(binary),
        args.verify_command,
        REPO_ROOT / "crates" / "mpdfu-cli" / "cli-grammar.json",
    )
    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
