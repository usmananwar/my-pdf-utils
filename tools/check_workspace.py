#!/usr/bin/env python3
"""Check the workspace crate graph follows the documented layering rules.

Usage:
    python tools/check_workspace.py [--manifest-path Cargo.toml]

The script runs `cargo metadata`, restricts itself to workspace-member
packages, and verifies the dependency direction documented in
docs/architecture.md:

    frontends (mpdfu-cli, mpdfu-gui)
        -> feature domains (mpdfu-pages, mpdfu-editing, ...)
        -> mpdfu-engine
        -> mpdfu-runtime

Rules enforced:
  * every expected workspace package is present;
  * mpdfu-runtime depends on no other workspace package;
  * mpdfu-engine depends at most on mpdfu-runtime;
  * a domain crate depends at most on mpdfu-engine and mpdfu-runtime
    (never on a frontend or another domain);
  * frontends may depend on any lower layer.

Exits 0 when the graph is valid, 1 with an explanation otherwise.
Requires Python 3.10+ and cargo on PATH. All paths are relative to the
current directory or the given manifest; nothing machine-specific.
"""

import argparse
import json
import subprocess
import sys

RUNTIME = "mpdfu-runtime"
ENGINE = "mpdfu-engine"
DOMAINS = [
    "mpdfu-pages",
    "mpdfu-editing",
    "mpdfu-conversion",
    "mpdfu-ocr",
    "mpdfu-forms",
    "mpdfu-security",
    "mpdfu-batch",
    "mpdfu-reader",
]
FRONTENDS = ["mpdfu-cli", "mpdfu-gui"]
EXPECTED = [RUNTIME, ENGINE, *DOMAINS, *FRONTENDS]

# Workspace packages each layer is allowed to depend on.
ALLOWED: dict[str, set[str]] = {RUNTIME: set(), ENGINE: {RUNTIME}}
for domain in DOMAINS:
    ALLOWED[domain] = {ENGINE, RUNTIME}
for frontend in FRONTENDS:
    ALLOWED[frontend] = {RUNTIME, ENGINE, *DOMAINS}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--manifest-path",
        default="Cargo.toml",
        help="path to the workspace manifest (default: Cargo.toml)",
    )
    args = parser.parse_args()

    proc = subprocess.run(
        [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--manifest-path",
            args.manifest_path,
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        print(f"error: cargo metadata failed:\n{proc.stderr}", file=sys.stderr)
        return 1

    metadata = json.loads(proc.stdout)
    members = set(metadata["workspace_members"])
    packages = {
        pkg["name"]: pkg for pkg in metadata["packages"] if pkg["id"] in members
    }

    errors: list[str] = []
    for name in EXPECTED:
        if name not in packages:
            errors.append(f"missing workspace package: {name}")

    for name, pkg in packages.items():
        allowed = ALLOWED.get(name)
        if allowed is None:
            errors.append(f"unexpected workspace package: {name}")
            continue
        for dep in pkg["dependencies"]:
            dep_name = dep["name"]
            if dep_name in EXPECTED and dep_name not in allowed:
                errors.append(f"{name} must not depend on {dep_name}")

    if errors:
        for error in errors:
            print(f"error: {error}", file=sys.stderr)
        return 1

    print("workspace graph ok:")
    for name in EXPECTED:
        deps = sorted(
            dep["name"]
            for dep in packages[name]["dependencies"]
            if dep["name"] in EXPECTED
        )
        print(f"  {name}: {', '.join(deps) if deps else '(no workspace deps)'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
