#!/usr/bin/env python3
"""Static and (optionally) runtime audit of the project's offline promise.

Usage (from the repository root):

    python tools/verify/offline_audit.py
    python tools/verify/offline_audit.py --root . --report-json <FILE>
    python tools/verify/offline_audit.py --self-test       # injection test
    python tools/verify/offline_audit.py --runtime         # egress-blocked tests

Static audit
  * Scans workspace Rust source (``crates/**/*.rs``) for network/socket/HTTP/
    TLS/update APIs and telemetry imports.
  * Scans the *direct* dependencies declared in each crate manifest (and the
    workspace manifest) against the same banned set. Transitive crates in
    ``Cargo.lock`` are reported as informational only: they are covered by
    ``cargo deny check`` (deny.toml) and are not product-originated code.
  * A documented allowlist (``tools/verify/offline_allowlist.json``, default
    empty) may exempt a specific file/token with a written reason.

Runtime audit (--runtime, opt-in because it re-runs the test suite)
  * On Linux, uses ``unshare -n`` when available for a hard egress block.
  * Elsewhere, sets dead-end proxy environment variables and reports clearly
    that this is a best-effort block, not a packet-capture guarantee.

Injection self-test (--self-test)
  * Creates a temporary crate tree with a forbidden import and asserts that
    the audit fails on it (never on the clean tree).

Requires Python 3.11+ (tomllib) and the standard library only.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from typing import Any

from verify_common import FAIL, PASS, PENDING, REPO_ROOT, Report, relative

# Word-boundary patterns so identifiers such as `hyperlink_color` do not
# trigger a false positive on the `hyper` crate name.
SOURCE_PATTERNS: dict[str, str] = {
    "std::net": r"\bstd\s*::\s*net\b",
    "TcpStream": r"\bTcpStream\b",
    "TcpListener": r"\bTcpListener\b",
    "UdpSocket": r"\bUdpSocket\b",
    "SocketAddr": r"\bSocketAddr\b",
    "tokio::net": r"\btokio\s*::\s*net\b",
    "reqwest": r"\breqwest\b",
    "ureq": r"\bureq\b",
    "hyper": r"\bhyper\b",
    "curl": r"\bcurl\b",
    "isahc": r"\bisahc\b",
    "attohttpc": r"\battohttpc\b",
    "native-tls": r"\bnative_tls\b|\bnative-tls\b",
    "openssl": r"\bopenssl\b|\bopenssl_sys\b",
    "rustls": r"\brustls\b",
    "sentry": r"\bsentry\b|\bsentry_core\b",
    "opentelemetry": r"\bopentelemetry\b",
    "self_update": r"\bself_update\b",
    "update-informer": r"\bupdate_informer\b|\bupdate-informer\b",
}
COMPILED = {name: re.compile(pattern) for name, pattern in SOURCE_PATTERNS.items()}
BANNED_DEPS = set(SOURCE_PATTERNS)
DEPENDENCY_KEYS = ("dependencies", "dev-dependencies", "build-dependencies")
ALLOWLIST_PATH = REPO_ROOT / "tools" / "verify" / "offline_allowlist.json"


def load_allowlist() -> list[dict[str, str]]:
    if not ALLOWLIST_PATH.is_file():
        return []
    try:
        data = json.loads(ALLOWLIST_PATH.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return []
    entries = data.get("exceptions", []) if isinstance(data, dict) else []
    return [entry for entry in entries if isinstance(entry, dict)]


def _exempt(path: str, token: str, allowlist: list[dict[str, str]]) -> str | None:
    for entry in allowlist:
        if entry.get("path") == path and entry.get("token") == token:
            return entry.get("reason", "no reason recorded")
    return None


def scan_source(root: pathlib.Path, allowlist: list[dict[str, str]]) -> list[dict[str, str]]:
    violations: list[dict[str, str]] = []
    crates = root / "crates"
    if not crates.is_dir():
        return violations
    for source in sorted(crates.rglob("*.rs")):
        relative_path = relative(source)
        try:
            lines = source.read_text(encoding="utf-8").splitlines()
        except UnicodeDecodeError:
            continue
        for number, line in enumerate(lines, start=1):
            for token, pattern in COMPILED.items():
                if pattern.search(line) and not _exempt(relative_path, token, allowlist):
                    violations.append(
                        {
                            "kind": "source-import",
                            "file": relative_path,
                            "line": str(number),
                            "token": token,
                            "detail": line.strip()[:120],
                        }
                    )
    return violations


def scan_manifests(root: pathlib.Path, allowlist: list[dict[str, str]]) -> list[dict[str, str]]:
    violations: list[dict[str, str]] = []
    manifests = [root / "Cargo.toml", *sorted((root / "crates").glob("*/Cargo.toml"))]
    for manifest in manifests:
        if not manifest.is_file():
            continue
        try:
            data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError) as exc:
            violations.append(
                {
                    "kind": "manifest-parse",
                    "file": relative(manifest),
                    "line": "0",
                    "token": "toml",
                    "detail": str(exc),
                }
            )
            continue
        dependency_tables = [data.get(key, {}) for key in DEPENDENCY_KEYS]
        workspace = data.get("workspace", {})
        if isinstance(workspace, dict):
            dependency_tables.append(workspace.get("dependencies", {}))
        for table in dependency_tables:
            if not isinstance(table, dict):
                continue
            for name, value in table.items():
                # `.workspace = true` entries still declare the crate name;
                # that is exactly what we want to check.
                if name.lower() in BANNED_DEPS and not _exempt(
                    relative(manifest), name.lower(), allowlist
                ):
                    violations.append(
                        {
                            "kind": "direct-dependency",
                            "file": relative(manifest),
                            "line": "0",
                            "token": name,
                            "detail": f"banned dependency declared: {name} = {value!r}",
                        }
                    )
    return violations


def lockfile_findings(root: pathlib.Path) -> list[str]:
    """Informational only: transitive crates are not product-originated code."""
    lock = root / "Cargo.lock"
    if not lock.is_file():
        return []
    names = set(re.findall(r'^name = "([^"]+)"', lock.read_text(encoding="utf-8"), re.MULTILINE))
    return sorted(name for name in names if name.lower() in BANNED_DEPS)


def emit_violations(report: Report, violations: list[dict[str, str]]) -> None:
    if not violations:
        report.ok("static audit", "no forbidden network/update imports or direct dependencies")
        return
    for item in violations:
        report.fail(
            f"{item['kind']}: {item['file']}:{item['line']}",
            f"{item['token']} - {item['detail']}",
        )


def runtime_audit(report: Report, root: pathlib.Path, timeout: float) -> None:
    """Best-effort offline test run; never claims a hard guarantee it cannot give."""
    unshare = shutil.which("unshare")
    env = os.environ.copy()
    for key in (
        "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy",
        "all_proxy",
    ):
        env[key] = "http://127.0.0.1:9"
    env["NO_PROXY"] = ""
    base = ["cargo", "test", "--locked", "--offline", "--workspace"]
    hard_block = bool(unshare and sys.platform.startswith("linux"))
    command = [unshare, "-n", *base] if hard_block else base
    try:
        proc = subprocess.run(
            command, cwd=str(root), env=env, capture_output=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        report.fail("offline runtime suite", str(exc))
        return
    stderr = proc.stderr.decode("utf-8", "replace")
    if hard_block and proc.returncode != 0 and "Operation not permitted" in stderr:
        # Hosted runners commonly lack CAP_SYS_ADMIN. Retry transparently and
        # report the weaker guarantee instead of failing on a tooling limit.
        hard_block = False
        try:
            proc = subprocess.run(
                base, cwd=str(root), env=env, capture_output=True, timeout=timeout, check=False
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            report.fail("offline runtime suite", str(exc))
            return
        stderr = proc.stderr.decode("utf-8", "replace")
        report.pending(
            "hard egress block",
            "unshare -n lacks CAP_SYS_ADMIN here; used dead-end proxy variables instead",
        )
    mode = (
        "hard egress block via unshare -n (Linux)"
        if hard_block
        else "dead-end proxy variables (best effort; not a packet-capture guarantee)"
    )
    tail = stderr.strip().splitlines()[-5:]
    report.check(
        "offline runtime suite",
        proc.returncode == 0,
        f"{mode}; exit {proc.returncode}" + (f"; tail: {' | '.join(tail)}" if tail else ""),
    )


def self_test(report: Report) -> None:
    """Injection test: a forbidden import must make the static audit fail."""
    violations: list[dict[str, str]] = []
    with tempfile.TemporaryDirectory(prefix="verify-offline-") as temp:
        root = pathlib.Path(temp)
        crate = root / "crates" / "injected"
        crate.mkdir(parents=True)
        (crate / "Cargo.toml").write_text(
            '[package]\nname = "injected"\nversion = "0.0.0"\n'
            '[dependencies]\nreqwest = "0.12"\n',
            encoding="utf-8",
        )
        (crate / "src").mkdir()
        (crate / "src" / "lib.rs").write_text(
            "use std::net::TcpStream;\npub fn probe() { let _ = TcpStream::connect(\"127.0.0.1:1\"); }\n",
            encoding="utf-8",
        )
        violations = scan_source(root, []) + scan_manifests(root, [])
    report.check(
        "injection self-test",
        len(violations) >= 3
        and any(item["kind"] == "source-import" for item in violations)
        and any(item["kind"] == "direct-dependency" for item in violations),
        f"injected forbidden import/dependency detected ({len(violations)} findings)",
        findings=violations,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", default=str(REPO_ROOT), help="repository root to scan")
    parser.add_argument("--runtime", action="store_true", help="also run offline tests")
    parser.add_argument("--runtime-timeout", type=float, default=900.0)
    parser.add_argument("--self-test", action="store_true", help="run the injection self-test")
    parser.add_argument("--report-json", default=None)
    args = parser.parse_args(argv)

    report = Report("offline audit")
    root = pathlib.Path(args.root).resolve()
    allowlist = load_allowlist()
    report.metadata["root"] = relative(root)
    report.metadata["allowlist_entries"] = len(allowlist)

    source_violations = scan_source(root, allowlist)
    manifest_violations = scan_manifests(root, allowlist)
    emit_violations(report, source_violations + manifest_violations)
    report.ok(
        "source coverage",
        f"scanned {len(list((root / 'crates').rglob('*.rs')))} Rust files and "
        f"{len(list((root / 'crates').glob('*/Cargo.toml')))} crate manifests",
    )

    findings = lockfile_findings(root)
    report.pending(
        "transitive lockfile crates",
        (
            "informational: "
            + (", ".join(findings) if findings else "none")
            + "; transitive crates are policy-checked by cargo deny, not product source"
        ),
    )

    if args.runtime:
        runtime_audit(report, root, args.runtime_timeout)
    else:
        report.pending("offline runtime suite", "not requested; pass --runtime to enable")

    report.pending(
        "link-click browser path",
        "external links are only handed to the OS by the GUI shell; no automated "
        "click-through test until the reader feature lands",
    )

    if args.self_test:
        self_test(report)

    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
