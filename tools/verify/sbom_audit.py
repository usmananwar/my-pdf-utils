#!/usr/bin/env python3
"""Deterministic SPDX-style inventory / SBOM and license-policy audit.

Usage (from the repository root):

    python tools/verify/sbom_audit.py --out <DIR> \
        [--manifest <DIR>/spdx-inventory.json] [--self-test] [--report-json <FILE>]

The script runs ``cargo metadata --format-version 1 --locked --offline``,
writes a stable SPDX-style JSON inventory (packages, versions, declared
licenses, workspace membership, direct/transitive classification) to a
caller-supplied path, and checks every package against the license policy in
``deny.toml``:

  * permissive licenses from ``[licenses].allow`` are accepted for linked code;
  * weak-copyleft entries from ``[licenses].exceptions`` are accepted only for
    the exact crate named there (helper-only exception);
  * disallowed, unknown or missing licenses fail the audit.

It also verifies notice-file completeness and reproducibility (two metadata
calls produce identical inventories), generates the release third-party notices
with ``tools/release/make_notices.py`` and checks that every inventoried
dependency is represented there. Inspection of installed release artifacts is
a separate manual/release-job gate.

Requires Python 3.11+ (tomllib) and the Python standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import subprocess
import sys
import tomllib

from typing import Any

from verify_common import REPO_ROOT, Report, relative, sha256_file

DENY = REPO_ROOT / "deny.toml"
NOTICE_FILES = ("LICENSE-MIT", "LICENSE-APACHE")
PENDING_VERSION = "1970-01-01T00:00:00Z"  # stable: deterministic regeneration


def cargo_metadata() -> dict[str, Any]:
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--offline"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo metadata failed: {proc.stderr.strip()[:400]}")
    return json.loads(proc.stdout)


def direct_dependency_names(metadata: dict[str, Any]) -> set[str]:
    members = set(metadata.get("workspace_members", []))
    names: set[str] = set()
    for pkg in metadata.get("packages", []):
        if pkg["id"] not in members:
            continue
        for dep in pkg.get("dependencies", []):
            names.add(dep["name"])
    return names


def build_inventory(metadata: dict[str, Any]) -> dict[str, Any]:
    members = set(metadata.get("workspace_members", []))
    direct = direct_dependency_names(metadata)
    packages: list[dict[str, Any]] = []
    for pkg in metadata.get("packages", []):
        is_workspace = pkg["id"] in members
        source = pkg.get("source")
        packages.append(
            {
                "SPDXID": f"SPDXRef-Package-{pkg['name']}-{pkg['version']}",
                "name": pkg["name"],
                "versionInfo": pkg["version"],
                "licenseDeclared": pkg.get("license"),
                "licenseConcluded": pkg.get("license"),
                "downloadLocation": (
                    "NOASSERTION" if source is None else str(source)
                ),
                "supplier": "Organization: self" if is_workspace else "NOASSERTION",
                "workspaceMember": is_workspace,
                "dependencyClass": "workspace"
                if is_workspace
                else ("direct" if pkg["name"] in direct else "transitive"),
            }
        )
    packages.sort(key=lambda item: (item["name"], item["versionInfo"]))
    return {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": "my-pdf-utils",
        "documentNamespace": "https://spdx.org/spdxdocs/my-pdf-utils-verification",
        "creationInfo": {
            "creators": ["Tool: tools/verify/sbom_audit.py"],
            "created": PENDING_VERSION,
            "comment": "created timestamp is fixed so regeneration is byte-for-byte reproducible",
        },
        "relationships": [
            {
                "spdxElementId": "SPDXRef-DOCUMENT",
                "relationshipType": "DESCRIBES",
                "relatedSpdxElement": "SPDXRef-Package-mpdfu-cli-0.1.0",
            }
        ],
        "packages": packages,
    }


def load_policy() -> tuple[set[str], dict[str, set[str]]]:
    data = tomllib.loads(DENY.read_text(encoding="utf-8"))
    licenses = data.get("licenses", {})
    allow = {str(item) for item in licenses.get("allow", [])}
    exceptions: dict[str, set[str]] = {}
    for entry in licenses.get("exceptions", []):
        crate = entry.get("crate")
        if crate:
            exceptions.setdefault(str(crate), set()).update(
                str(item) for item in entry.get("allow", [])
            )
    return allow, exceptions


def license_ok(expression: str, permitted: set[str]) -> bool:
    """Evaluate the SPDX subset used by Cargo manifests.

    ``/`` is treated as an OR alias (common in older crates), ``AND`` requires
    every branch, ``OR`` accepts any branch, and ``A WITH B`` is accepted when
    either the compound or its base license is permitted.
    """
    normalized = re.sub(
        r"([A-Za-z0-9.+-]+)\s+WITH\s+([A-Za-z0-9.+-]+)",
        r"\1_WITH_\2",
        expression.replace("/", " OR "),
        flags=re.IGNORECASE,
    )
    for group in (part.strip() for part in normalized.split(" AND ") if part.strip()):
        options = [part.strip("() ") for part in group.split(" OR ") if part.strip("() ")]
        accepted = False
        for option in options:
            if option in permitted:
                accepted = True
                break
            if "_WITH_" in option and option.split("_WITH_", 1)[0] in permitted:
                accepted = True
                break
        if not accepted:
            return False
    return True


def policy_violations(
    inventory: dict[str, Any], allow: set[str], exceptions: dict[str, set[str]]
) -> list[str]:
    violations: list[str] = []
    for pkg in inventory["packages"]:
        name = pkg["name"]
        expression = pkg.get("licenseDeclared")
        if not expression:
            violations.append(f"{name} {pkg['versionInfo']}: missing declared license")
            continue
        permitted = set(allow) | exceptions.get(name, set())
        if license_ok(str(expression), permitted):
            continue
        violations.append(
            f"{name} {pkg['versionInfo']}: disallowed/unknown license {expression!r}"
        )
    return violations


def write_inventory(inventory: dict[str, Any], path: pathlib.Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(inventory, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def notices(report: Report, out: pathlib.Path, inventory: dict[str, Any]) -> None:
    manifest: dict[str, Any] = {}
    for name in NOTICE_FILES:
        path = REPO_ROOT / name
        if path.is_file() and path.stat().st_size > 0:
            manifest[name] = {"size_bytes": path.stat().st_size, "sha256": sha256_file(path)}
        else:
            manifest[name] = None
    missing = [name for name, info in manifest.items() if info is None]
    report.check("notices/files", not missing, f"missing or empty: {missing}" if missing else "both notice files present")

    workspaces = [pkg for pkg in inventory["packages"] if pkg["workspaceMember"]]
    unlicensed = [pkg["name"] for pkg in workspaces if not pkg.get("licenseDeclared")]
    report.check(
        "notices/workspace-licenses",
        not unlicensed,
        f"{len(workspaces)} workspace packages; missing license: {unlicensed}",
    )
    path = out / "notices-manifest.json"
    path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    generated_notices(report, out, inventory)
    report.pending(
        "notices/installed-artifacts",
        "installed installer/package trees are audited by tools/release/audit_package.py "
        "in the release workflow; this offline audit does not download release artifacts",
    )


def generated_notices(report: Report, out: pathlib.Path, inventory: dict[str, Any]) -> None:
    """Generate the release notices bundle and check it covers the inventory."""
    script = REPO_ROOT / "tools" / "release" / "make_notices.py"
    ocr_notice = REPO_ROOT / "packaging" / "notices" / "OCR-NOTICE.md"
    if not script.is_file() or not ocr_notice.is_file():
        report.fail(
            "notices/generated-content",
            f"missing generator {relative(script)} or OCR notice {relative(ocr_notice)}",
        )
        return
    target = out / "notices" / "THIRD-PARTY-NOTICES.md"
    manifest = target.with_suffix(".json")
    try:
        proc = subprocess.run(
            [
                sys.executable, str(script), "--out", str(target),
                "--version", "0.1.0", "--commit", "verification",
                "--ocr-notice", str(ocr_notice), "--manifest-out", str(manifest),
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=180,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        report.fail("notices/generated-content", str(exc))
        return
    if proc.returncode != 0 or not target.is_file() or not target.stat().st_size:
        report.fail(
            "notices/generated-content",
            f"generator exit {proc.returncode}: {(proc.stderr or proc.stdout).strip()[-300:]}",
        )
        return
    text = target.read_text(encoding="utf-8", errors="replace")
    sections = (
        "# Third-party notices",
        "## Rust dependencies with shipped license texts",
        "## Bundled OCR helper and language data",
    )
    missing_sections = [section for section in sections if section not in text]
    external = [pkg for pkg in inventory["packages"] if not pkg["workspaceMember"]]
    unlisted = [
        f"{pkg['name']} {pkg['versionInfo']}"
        for pkg in external
        if f"`{pkg['name']} {pkg['versionInfo']}`" not in text
    ]
    report.check(
        "notices/generated-content",
        not missing_sections and not unlisted,
        f"{len(external)} inventoried dependencies, {len(unlisted)} unlisted, "
        f"missing sections={missing_sections}; report={relative(target)}",
        unlisted=unlisted[:10],
    )


def self_test(report: Report) -> None:
    allow, exceptions = load_policy()
    fake = {
        "packages": [
            {"name": "example-good", "versionInfo": "1.0", "licenseDeclared": "MIT OR Apache-2.0"},
            {"name": "example-alias", "versionInfo": "1.0", "licenseDeclared": "MIT/Apache-2.0"},
            {
                "name": "epaint_default_fonts",
                "versionInfo": "1.0",
                "licenseDeclared": "OFL-1.1",
            },
            {"name": "example-bad", "versionInfo": "1.0", "licenseDeclared": "AGPL-3.0-only"},
            {"name": "example-unknown", "versionInfo": "1.0", "licenseDeclared": None},
        ]
    }
    violations = policy_violations(fake, allow, exceptions)
    bad_names = {line.split(" ")[0] for line in violations}
    report.check(
        "policy-self-test",
        {"example-bad", "example-unknown"}.issubset(bad_names)
        and not ({"example-good", "example-alias", "epaint_default_fonts"} & bad_names),
        f"injected packages rejected: {sorted(bad_names)}",
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for inventory/notices")
    parser.add_argument("--manifest", default=None, help="inventory output path")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--report-json", default=None)
    args = parser.parse_args(argv)

    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    manifest_path = pathlib.Path(args.manifest) if args.manifest else out / "spdx-inventory.json"
    report = Report("SBOM audit")
    try:
        first = build_inventory(cargo_metadata())
        second = build_inventory(cargo_metadata())
    except (RuntimeError, json.JSONDecodeError, KeyError) as exc:
        report.fail("metadata", str(exc))
        return report.finish(args.report_json)

    write_inventory(first, manifest_path)
    digest = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    report.check(
        "inventory/generated",
        bool(first["packages"]),
        f"{len(first['packages'])} packages -> {relative(manifest_path)} (sha256 {digest[:12]})",
    )
    report.check(
        "inventory/reproducible",
        first == second,
        "two cargo metadata calls produced identical inventories",
    )
    report.ok(
        "inventory/dependency-classes",
        ", ".join(
            f"{cls}={sum(1 for p in first['packages'] if p['dependencyClass'] == cls)}"
            for cls in ("workspace", "direct", "transitive")
        ),
    )

    allow, exceptions = load_policy()
    violations = policy_violations(first, allow, exceptions)
    if violations:
        for item in violations[:20]:
            report.fail("license/policy", item)
        if len(violations) > 20:
            report.fail("license/policy", f"...and {len(violations) - 20} more")
    else:
        report.ok(
            "license/policy",
            f"all {len(first['packages'])} packages match the deny.toml policy",
        )
    report.ok(
        "license/policy-source",
        f"{len(allow)} allowed licenses, {len(exceptions)} helper exception(s) from {relative(DENY)}",
    )

    notices(report, out, first)
    if args.self_test:
        self_test(report)
    return report.finish(args.report_json)


if __name__ == "__main__":
    raise SystemExit(main())
