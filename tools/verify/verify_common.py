#!/usr/bin/env python3
"""Shared helpers for the tools/verify quality harnesses.

This module is imported by the other scripts in this directory. It provides:

  * repository-root discovery (no machine-specific absolute paths),
  * a subprocess wrapper for the built CLI with timeouts and structured
    results,
  * a dependency-free JSON Schema structural validator for the schema
    subset used by the committed CLI schemas, and
  * a small PASS / FAIL / PENDING report accumulator with a structured
    JSON summary.

Every harness prints human-readable lines and may write a JSON report to a
caller-supplied path. A harness exits non-zero only on real FAIL results;
PENDING results are always reported with an explicit reason and never
silently skipped.

Requires Python 3.11+ (tomllib) and the Python standard library only.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys
from dataclasses import dataclass, field
from typing import Any

PASS = "PASS"
FAIL = "FAIL"
PENDING = "PENDING"
ADVISORY = "ADVISORY"

# ---------------------------------------------------------------------------
# Paths
# ---------------------------------------------------------------------------

SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]  # tools/verify -> tools -> repo root
CLI_SCHEMAS = REPO_ROOT / "crates" / "mpdfu-cli" / "schemas"


def default_cli_path() -> str:
    """Return the conventional debug binary path for this platform."""
    name = "mpdfu.exe" if os.name == "nt" else "mpdfu"
    return str(REPO_ROOT / "target" / "debug" / name)


def relative(path: pathlib.Path | str) -> str:
    """Render a path relative to the repository root when possible."""
    try:
        return pathlib.Path(path).resolve().relative_to(REPO_ROOT).as_posix()
    except (ValueError, OSError):
        return str(path)


# ---------------------------------------------------------------------------
# CLI subprocess wrapper
# ---------------------------------------------------------------------------

TIMEOUT_SENTINEL = -999


@dataclass
class CliResult:
    code: int
    stdout: str
    stderr: str
    timed_out: bool = False
    elapsed_s: float = 0.0

    @property
    def ok(self) -> bool:
        return self.code == 0 and not self.timed_out

    def combined(self) -> str:
        return f"{self.stdout}\n{self.stderr}"


def run_cli(
    binary: str,
    args: list[str],
    *,
    timeout: float = 30.0,
    env: dict[str, str] | None = None,
    stdin_data: bytes | None = None,
    cwd: str | pathlib.Path | None = None,
) -> CliResult:
    """Run the built CLI with closed stdin by default and a hard timeout.

    ``env`` is merged over the current environment; pass keys mapped to
    ``None`` via the caller's own dict handling when removal is needed (use
    ``run_cli_env`` for that). Password-related variables are removed by
    default so a developer's environment cannot change contract outcomes.
    """
    import time

    child_env = os.environ.copy()
    child_env.pop("MPDFU_PASSWORD", None)
    if env:
        child_env.update(env)
    start = time.perf_counter()
    try:
        proc = subprocess.run(
            [binary, *[str(a) for a in args]],
            capture_output=True,
            input=stdin_data if stdin_data is not None else b"",
            env=child_env,
            cwd=str(cwd) if cwd else None,
            timeout=timeout,
            check=False,
        )
        elapsed = time.perf_counter() - start
        return CliResult(
            proc.returncode,
            proc.stdout.decode("utf-8", "replace"),
            proc.stderr.decode("utf-8", "replace"),
            False,
            elapsed,
        )
    except subprocess.TimeoutExpired as exc:
        elapsed = time.perf_counter() - start
        return CliResult(
            TIMEOUT_SENTINEL,
            (exc.stdout or b"").decode("utf-8", "replace")
            if isinstance(exc.stdout, bytes)
            else str(exc.stdout or ""),
            (exc.stderr or b"").decode("utf-8", "replace")
            if isinstance(exc.stderr, bytes)
            else str(exc.stderr or ""),
            True,
            elapsed,
        )
    except OSError as exc:
        return CliResult(-1, "", f"cannot launch {binary}: {exc}", False, 0.0)


def looks_like_panic(result: CliResult) -> bool:
    """True when a CLI run emitted a Rust panic marker."""
    text = f"{result.stdout}\n{result.stderr}".lower()
    return "panicked at" in text or "thread 'main' panicked" in text


# ---------------------------------------------------------------------------
# Dependency-free JSON Schema validator (supported subset)
# ---------------------------------------------------------------------------

def _resolve_ref(root: dict[str, Any], reference: str) -> Any | None:
    if not reference.startswith("#"):
        return None
    node: Any = root
    for part in reference.lstrip("#").split("/"):
        if not part:
            continue
        if not isinstance(node, dict):
            return None
        node = node.get(part.replace("~1", "/").replace("~0", "~"))
        if node is None:
            return None
    return node


def _type_matches(expected: str, value: Any) -> bool:
    if expected == "object":
        return isinstance(value, dict)
    if expected == "array":
        return isinstance(value, list)
    if expected == "string":
        return isinstance(value, str)
    if expected == "boolean":
        return isinstance(value, bool)
    if expected == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected == "null":
        return value is None
    return False


def validate_json_schema(
    schema: dict[str, Any], instance: Any, *, path: str = "$"
) -> list[str]:
    """Validate ``instance`` against the committed CLI schema subset.

    Supported keywords: ``$ref``, ``anyOf``, ``const``, ``enum``, ``type``,
    ``minimum``, ``maximum``, ``minLength``, ``required``, ``properties``,
    ``additionalProperties`` and ``items``. Returns a list of violations;
    an empty list means the instance is valid.
    """
    errors: list[str] = []
    _validate_inner(schema, schema, instance, path, errors)
    return errors


def _validate_inner(
    root: dict[str, Any],
    schema: Any,
    value: Any,
    path: str,
    errors: list[str],
) -> None:
    if not isinstance(schema, dict):
        return
    if "$ref" in schema:
        target = _resolve_ref(root, str(schema["$ref"]))
        if target is None:
            errors.append(f"{path}: unresolved $ref {schema['$ref']}")
        else:
            _validate_inner(root, target, value, path, errors)
        return
    if "anyOf" in schema:
        matched = False
        for subschema in schema["anyOf"]:
            inner: list[str] = []
            _validate_inner(root, subschema, value, path, inner)
            if not inner:
                matched = True
                break
        if not matched:
            errors.append(f"{path}: does not match any anyOf schema")
        return
    if "const" in schema:
        if value != schema["const"]:
            errors.append(f"{path}: expected const {schema['const']!r}, got {value!r}")
        return
    if "enum" in schema:
        if value not in schema["enum"]:
            errors.append(f"{path}: {value!r} is not an allowed enum value")
    if "type" in schema:
        expected = schema["type"]
        names = [expected] if isinstance(expected, str) else list(expected)
        if not any(_type_matches(str(name), value) for name in names):
            errors.append(f"{path}: expected type {expected}, got {type(value).__name__}")
            return
    if "minimum" in schema and isinstance(value, (int, float)) and not isinstance(value, bool):
        if value < schema["minimum"]:
            errors.append(f"{path}: {value} below minimum {schema['minimum']}")
    if "maximum" in schema and isinstance(value, (int, float)) and not isinstance(value, bool):
        if value > schema["maximum"]:
            errors.append(f"{path}: {value} above maximum {schema['maximum']}")
    if "minLength" in schema and isinstance(value, str):
        if len(value) < schema["minLength"]:
            errors.append(f"{path}: string shorter than minLength {schema['minLength']}")
    if isinstance(value, dict):
        for name in schema.get("required", []):
            if name not in value:
                errors.append(f"{path}: missing required property '{name}'")
        properties = schema.get("properties", {})
        additional = schema.get("additionalProperties", True)
        for key, child in value.items():
            child_path = f"{path}.{key}"
            if key in properties:
                _validate_inner(root, properties[key], child, child_path, errors)
            elif additional is False:
                errors.append(f"{child_path}: additional property not allowed")
            elif isinstance(additional, dict):
                _validate_inner(root, additional, child, child_path, errors)
    if isinstance(value, list) and "items" in schema:
        for index, child in enumerate(value):
            _validate_inner(root, schema["items"], child, f"{path}[{index}]", errors)


def load_json(path: pathlib.Path | str) -> dict[str, Any]:
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


# ---------------------------------------------------------------------------
# Report accumulator
# ---------------------------------------------------------------------------

@dataclass
class Report:
    title: str
    checks: list[dict[str, Any]] = field(default_factory=list)
    metadata: dict[str, Any] = field(default_factory=dict)

    def add(
        self,
        name: str,
        status: str,
        detail: str = "",
        **data: Any,
    ) -> None:
        record: dict[str, Any] = {"name": name, "status": status, "detail": detail}
        if data:
            record["data"] = data
        self.checks.append(record)
        print(f"[{status}] {name}" + (f": {detail}" if detail else ""))

    def ok(self, name: str, detail: str = "", **data: Any) -> None:
        self.add(name, PASS, detail, **data)

    def fail(self, name: str, detail: str = "", **data: Any) -> None:
        self.add(name, FAIL, detail, **data)

    def pending(self, name: str, reason: str, **data: Any) -> None:
        self.add(name, PENDING, reason, **data)

    def check(self, name: str, condition: bool, detail: str = "", **data: Any) -> bool:
        self.add(name, PASS if condition else FAIL, detail, **data)
        return condition

    def counts(self) -> dict[str, int]:
        return {
            status: sum(1 for c in self.checks if c["status"] == status)
            for status in (PASS, FAIL, PENDING, ADVISORY)
        }

    def to_dict(self) -> dict[str, Any]:
        return {
            "tool": self.title,
            "metadata": self.metadata,
            "summary": self.counts(),
            "checks": self.checks,
        }

    def finish(self, report_json: str | None = None) -> int:
        counts = self.counts()
        summary = (
            f"\n{self.title}: "
            f"{counts[PASS]} pass, {counts[FAIL]} fail, {counts[PENDING]} pending"
        )
        if counts[ADVISORY]:
            summary += f", {counts[ADVISORY]} advisory (not release gates)"
        print(summary)
        if report_json:
            out = pathlib.Path(report_json)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(
                json.dumps(self.to_dict(), indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
            print(f"wrote report: {relative(out)}")
        return 1 if counts[FAIL] else 0


# ---------------------------------------------------------------------------
# Common argparse options
# ---------------------------------------------------------------------------

def add_common_args(parser: argparse.ArgumentParser, *, cli: bool = True) -> None:
    if cli:
        parser.add_argument(
            "--mpdfu",
            default=default_cli_path(),
            help="path to the built mpdfu binary (default: target/debug/mpdfu)",
        )
    parser.add_argument(
        "--report-json",
        default=None,
        help="optional path for a machine-readable JSON report",
    )


def sha256_file(path: pathlib.Path) -> str:
    import hashlib

    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()
