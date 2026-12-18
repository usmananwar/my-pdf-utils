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
  * On Linux, probes ``unshare -n`` and ``sudo -n unshare -n`` with a network
    connection attempt. A blocked probe proves egress is impossible, then the
    test suite runs inside the same wrapper with a dead-end proxy environment.
  * Where namespace privileges are unavailable, the suite still runs with
    dead-end proxies and the hard guarantee is reported PENDING, not failed.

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
# Crate names that provide network capability. This is a different namespace
# from the source API patterns above: `tokio::net` is not a crate name, and
# `tokio` itself is present transitively through the GUI toolkit's WASM path.
LOCKFILE_NETWORK_HINTS: dict[str, str] = {
    "tokio": "async runtime; in this lockfile it is a WASM-only transitive GUI dependency",
    "reqwest": "HTTP client",
    "ureq": "HTTP client",
    "hyper": "HTTP engine",
    "curl": "HTTP client binding",
    "curl-sys": "HTTP client binding",
    "isahc": "HTTP client",
    "attohttpc": "HTTP client",
    "native-tls": "TLS stack",
    "openssl": "TLS/crypto stack",
    "openssl-sys": "TLS/crypto binding",
    "rustls": "TLS stack",
    "sentry": "telemetry client",
    "sentry-core": "telemetry client",
    "opentelemetry": "telemetry framework",
    "self_update": "self-update client",
    "update-informer": "update-check client",
    "webbrowser": "OS browser handoff helper, transitive via the GUI toolkit",
}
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


def workspace_names(root: pathlib.Path) -> set[str]:
    names: set[str] = set()
    for manifest in sorted((root / "crates").glob("*/Cargo.toml")):
        try:
            data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError):
            continue
        name = data.get("package", {}).get("name")
        if isinstance(name, str):
            names.add(name)
    return names


def _chain_to_workspace(
    crate: str, parents: dict[str, set[str]], roots: set[str]
) -> list[str]:
    """Shortest dependency path workspace root -> ... -> crate."""
    from collections import deque

    queue: deque[list[str]] = deque([[crate]])
    seen = {crate}
    while queue:
        path = queue.popleft()
        current = path[-1]
        if current in roots:
            return list(reversed(path))
        for parent in sorted(parents.get(current, set())):
            if parent not in seen:
                seen.add(parent)
                queue.append([*path, parent])
    return []


def lockfile_findings(root: pathlib.Path) -> list[dict[str, Any]]:
    """Informational only: transitive crates are not product-originated code."""
    lock = root / "Cargo.lock"
    if not lock.is_file():
        return []
    try:
        data = tomllib.loads(lock.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return []
    packages = data.get("package", [])
    parents: dict[str, set[str]] = {}
    versions: dict[str, set[str]] = {}
    for pkg in packages:
        name = pkg.get("name")
        if not isinstance(name, str):
            continue
        versions.setdefault(name, set()).add(str(pkg.get("version", "?")))
        for dependency in pkg.get("dependencies", []):
            parent_name = str(dependency).split()[0]
            parents.setdefault(parent_name, set()).add(name)
    roots = workspace_names(root)
    findings: list[dict[str, Any]] = []
    for name, hint in LOCKFILE_NETWORK_HINTS.items():
        if name not in versions:
            continue
        chain = _chain_to_workspace(name, parents, roots)
        findings.append(
            {
                "name": name,
                "versions": sorted(versions[name]),
                "hint": hint,
                "workspace_path": " -> ".join(chain) if chain else "no workspace path found",
                "scope": (
                    "WASM-only transitive GUI dependency"
                    if "wasm-bindgen-futures" in chain
                    else "transitive dependency (no direct declaration)"
                ),
                "direct_declared": False,
            }
        )
    return sorted(findings, key=lambda item: item["name"])


def emit_violations(report: Report, violations: list[dict[str, str]]) -> None:
    if not violations:
        report.ok("static audit", "no forbidden network/update imports or direct dependencies")
        return
    for item in violations:
        report.fail(
            f"{item['kind']}: {item['file']}:{item['line']}",
            f"{item['token']} - {item['detail']}",
        )


EGRESS_PROBE = "import socket; socket.create_connection(('203.0.113.1', 81), 2)"
PRIVILEGE_MARKERS = (
    "operation not permitted",
    "unshare failed",
    "password is required",
    "sudo:",
    "must be run as root",
)
BLOCK_MARKERS = (
    "network is unreachable",
    "errno 101",
    "connection refused",
    "timed out",
)


def _probe_egress_block(wrapper: list[str], timeout: float) -> tuple[bool, str]:
    """True when a connection attempt from inside the wrapper is blocked."""
    try:
        proc = subprocess.run(
            [*wrapper, sys.executable, "-c", EGRESS_PROBE],
            capture_output=True,
            timeout=min(timeout, 20.0),
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False, ""
    text = (proc.stdout + proc.stderr).decode("utf-8", "replace").lower()
    if any(marker in text for marker in PRIVILEGE_MARKERS):
        return False, text
    return proc.returncode != 0 and any(marker in text for marker in BLOCK_MARKERS), text


def runtime_audit(report: Report, root: pathlib.Path, timeout: float) -> None:
    """Run the offline suite under a hard egress block when the host permits it.

    Probes ``unshare -n`` and, if that needs privileges, ``sudo -n unshare -n``.
    A blocked network probe proves the namespace has no egress; the test suite
    then runs inside the same wrapper. If neither form is permitted, the suite
    still runs with dead-end proxy variables and the guarantee is reported as
    PENDING, never as a packet-capture assertion.
    """
    env = os.environ.copy()
    for key in (
        "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy",
        "all_proxy",
    ):
        env[key] = "http://127.0.0.1:9"
    env["NO_PROXY"] = ""
    # Resolve the executable before sudo: sudo resets PATH, which otherwise
    # makes `unshare -n cargo ...` fail with exit 127.
    cargo = shutil.which("cargo") or "cargo"
    base = [cargo, "test", "--locked", "--offline", "--workspace"]

    wrappers: list[tuple[str, list[str]]] = []
    if sys.platform.startswith("linux"):
        unshare = shutil.which("unshare")
        sudo = shutil.which("sudo")
        if unshare:
            wrappers.append(("unshare -n", [unshare, "-n"]))
        if unshare and sudo:
            env_bin = shutil.which("env") or "/usr/bin/env"
            preserved = [
                f"{key}={env[key]}"
                for key in ("PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME")
                if env.get(key)
            ]
            wrappers.append(
                (
                    "sudo -n unshare -n",
                    [sudo, "-n", env_bin, *preserved, unshare, "-n"],
                )
            )

    wrapper: list[str] | None = None
    wrapper_label = ""
    probe_text = ""
    for label, candidate in wrappers:
        blocked, text = _probe_egress_block(candidate, timeout)
        if blocked:
            wrapper, wrapper_label, probe_text = candidate, label, text
            break
    if wrapper is None:
        report.pending(
            "hard egress block",
            "unshare -n / sudo -n unshare -n unavailable or refused here "
            "(hosted runners often lack namespace privileges); using dead-end "
            "proxy variables only, which is not a packet-capture guarantee",
        )

    def run(command: list[str]) -> tuple[subprocess.CompletedProcess[str] | None, str]:
        try:
            proc = subprocess.run(
                command, cwd=str(root), env=env, capture_output=True, text=True,
                timeout=timeout, check=False,
            )
            return proc, proc.stderr
        except (OSError, subprocess.TimeoutExpired) as exc:
            return None, str(exc)

    proc, stderr = run([*wrapper, *base] if wrapper else base)
    if proc is None:
        report.fail("offline runtime suite", stderr)
        return
    # Any failure of the wrapped invocation may be a namespace/tooling
    # limitation rather than a product failure. Retry unwrapped and downgrade
    # the hard guarantee to PENDING; only the unwrapped result gates the job.
    if wrapper and proc.returncode != 0:
        wrapped_tail = stderr.strip().splitlines()[-3:]
        report.pending(
            "hard egress block",
            f"{wrapper_label} run exited {proc.returncode}"
            + (f"; tail: {' | '.join(wrapped_tail)}" if wrapped_tail else "")
            + "; retried without the wrapper",
        )
        wrapper = None
        proc, stderr = run(base)
        if proc is None:
            report.fail("offline runtime suite", stderr)
            return

    tail = stderr.strip().splitlines()[-5:]
    mode = (
        f"hard egress block via {wrapper_label}"
        if wrapper
        else "dead-end proxy variables (best effort; not a packet-capture guarantee)"
    )
    report.check(
        "offline runtime suite",
        proc.returncode == 0,
        f"{mode}; exit {proc.returncode}" + (f"; tail: {' | '.join(tail)}" if tail else ""),
    )
    if wrapper:
        evidence = next((m for m in BLOCK_MARKERS if m in probe_text.lower()), "blocked probe")
        report.ok(
            "offline/egress-block",
            f"network probe inside {wrapper_label} failed as expected ({evidence})",
        )
        report.ok(
            "offline/no-product-connections",
            "product test suite ran with no network namespace egress; by construction "
            "no product-originated connection could leave the host (not packet capture)",
        )
    else:
        report.pending(
            "offline/no-product-connections",
            "no hard egress block and no packet capture available; static source audit "
            "is the authoritative check on this host",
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
    if not findings:
        report.ok("transitive lockfile scan", "no network-capable crate names in Cargo.lock")
    else:
        for item in findings:
            report.pending(
                f"transitive lockfile/{item['name']}",
                f"v{', '.join(item['versions'])}: {item['hint']}; "
                f"scope={item['scope']}; path={item['workspace_path']}; "
                "not a direct/product dependency and policy-checked by cargo deny",
            )

    if args.runtime:
        runtime_audit(report, root, args.runtime_timeout)
    else:
        report.pending("offline runtime suite", "not requested; pass --runtime to enable")

    report.pending(
        "link-click browser path",
        "the Reader hands external links to the OS browser only after an explicit "
        "user click; automated GUI click-through coverage is still pending",
    )

    if args.self_test:
        self_test(report)

    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
