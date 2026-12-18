# Security policy

my-pdf-utils is an offline desktop application. It still parses untrusted
documents and runs local helpers, so security reports are welcome.

## Supported versions

| Version | Supported |
| --- | --- |
| 0.1.x (technical preview) | Best effort - fixes land on `usman_develop` |
| < 0.1 | Not supported |

Pre-1.0 releases are technical previews. Security fixes are shipped in a new
release; there are no auto-updates, so updating is manual
([docs/updating.md](docs/updating.md)).

## Reporting a vulnerability

Use **GitHub private vulnerability reporting**: go to the repository's
**Security** tab -> **Report a vulnerability**. This opens a private advisory
visible only to you and the maintainers. Please do not open a public issue for
an exploitable problem first.

There is no dedicated security e-mail address or PGP key; GitHub private
advisories are the supported channel. Do not include passwords, private keys,
personal documents or other secrets in reports - a minimal generated sample is
enough.

Include: affected version/commit, platform, a description, reproduction steps
or a minimal file, impact, and any suggested fix.

## What to expect

This is a volunteer preview project: reports are acknowledged and triaged on a
best-effort basis. If the report is valid, a fix and a coordinated advisory are
prepared and you are credited unless you ask otherwise. Please allow time for a
release before public disclosure.

## In scope (examples)

- Memory-safety or denial-of-service bugs in PDF/ePub/CBZ parsing.
- Path traversal, unsafe file handling or partial-output issues (batch, output
  naming, printer watcher).
- Signature verification bypasses or wrong "trusted" results.
- Redaction that leaves recoverable sensitive content.
- Installer or packaging integrity issues (unexpected network access, missing
  checksum enforcement, privilege escalation in print scripts).
- Secret leakage (passwords in logs, argv where avoidable, JSON output).

## Out of scope

- Issues in third-party OCR helper/data: report them upstream (notices in
  `licenses/` name the projects).
- OS warnings about unsigned builds (SmartScreen/Gatekeeper): documented, not a
  vulnerability.
- Social engineering, physical access, or attacks requiring a compromised
  machine.
- Permission-bit behaviour of a PDF viewer that ignores document restrictions
  (the PDF permission model is advisory by design; see
  [docs/encryption.md](docs/encryption.md)).
- Findings from unsupported platforms or from modified builds.
