# Encryption and permissions

Protect, re-protect, and unprotect PDF documents locally: AES-256
encryption, independent open (user) and owner passwords, a configurable
permission set, and password/permission changes only when the current
password is known. Nothing leaves your machine, and unknown passwords are
never cracked, guessed, or bypassed.

The implementation lives in `mpdfu-security` (user-facing operations,
CLI handlers, GUI state) on top of `mpdfu-engine` (PDF writing and
encryption). The CLI verbs are `encrypt`, `decrypt`, and `permissions`;
the GUI exposes the same operations on the Security & Signing screen.

## What is written

New protection always uses the standard security handler with:

- **AES-256**, PDF 2.0 security handler: encryption dictionary `/V 5`,
  `/R 6`, crypt filter method `AESV3` for strings and streams
  (`/CF /StdCF`, `/StmF /StdCF`, `/StrF /StdCF`), metadata encrypted.
- A fresh 256-bit file encryption key, fresh salts, and fresh per-object
  initialisation vectors from the operating system's random source for
  every output. Encrypted output is therefore never byte-identical
  between runs, even with `--deterministic` (which only stabilises
  naming and timestamps).
- A `/ID` file identifier (generated when the input has none), the
  48-byte `/O`/`/U` entries, 32-byte `/OE`/`/UE`, and the 16-byte `/Perms`
  block, as the specification requires for revision 6.

Reading is broader than writing: existing RC4-40, RC4-128, AES-128, and
AES-256 documents open with their user or owner password (see the engine
docs). Only AES-256 is produced.

## Passwords

| Password | Meaning |
| --- | --- |
| Open (user) | Opens the document under the permission restrictions. May be empty. |
| Owner | Always opens with full access and can change or remove protection. |

- Passwords may be up to 127 UTF-8 bytes (`R 6`); longer input is
  truncated by the specification's algorithm. Text that the handler
  cannot represent (invalid UTF-8 from the CLI, or prohibited Unicode
  sequences) is a usage error.
- An **empty owner password falls back to the open password**, so a
  document can always be opened and unprotected by whoever knows the open
  password.
- An **empty open password** means the document opens without asking for
  anything. Permissions still apply in cooperating viewers, but anyone
  can open it; the tool warns about this combination.
- `encrypt` refuses a request that neither sets a non-empty password nor
  restricts anything, because the output would protect nothing.
- Omitted new passwords: for a protected input, the current password is
  reused; for a plain input, the open password is empty and the owner
  password follows it.

Passwords are held in the runtime's redacted, zeroizing secret type for
the duration of the operation. They are never written to logs, JSON
results, error messages, presets, settings, diagnostics, or temporary
files. The current password can come from `--password`, `MPDFU_PASSWORD`,
or `--password-stdin` (see the CLI contract); new passwords are
command-line values, so they are visible in the process argument list
like any other flag value - pass the current password through the safer
sources when that matters.

## Permissions

A set bit in the `/P` integer means the operation is **allowed**
(ISO 32000-2 7.6.4.2). The tool always writes the reserved bits correctly
(bits 1-2 zero, bits 7-8 and 13-32 one; the result is the usual 32-bit
signed value, for example `-4` for unrestricted and `-3904` for nothing
allowed) and keeps the accessibility bit allowed (PDF 2.0 deprecates it;
assistive technology must be able to read).

| Flag name | Controls |
| --- | --- |
| `print` | Printing (at reduced quality unless high-quality print is also allowed) |
| `high-quality-print` | Printing a faithful, high-quality copy |
| `modify` | Changing document contents |
| `copy` | Copying or extracting text and graphics (`extract` is an alias) |
| `annotate` | Adding or editing annotations |
| `fill-forms` | Filling existing form fields |
| `assemble` | Inserting, rotating, or deleting pages |

Permissions are a **viewer-enforced convention, not a cryptographic
guarantee**: a viewer that ignores them can do anything, and anyone who
can open a document can usually re-save its content. The encryption is
what protects the content from people without a password.

`permissions` also always grants accessibility; there is no flag for it.

## CLI

```
mpdfu encrypt <INPUT> [--out <PATH>] [--user-password <PW>]
      [--owner-password <PW>] [--allow-<PERM> | --deny-<PERM>]...
mpdfu decrypt <INPUT> [--out <PATH>]
mpdfu permissions <INPUT> [--out <PATH>] [--user-password <PW>]
      [--owner-password <PW>] [--allow-<PERM> | --deny-<PERM>]...
```

Global flags (`--json`, `--out-dir`, `--overwrite`, `--dry-run`, `--yes`,
`--quiet`/`--verbose`, `--deterministic`, `--password`/`--password-stdin`)
work as documented in the [CLI contract](../crates/mpdfu-cli/README.md).

Examples:

```sh
# Encrypt with both passwords, allowing everything.
mpdfu encrypt report.pdf --user-password open --owner-password owner

# Open freely, but restrict copying and modification.
mpdfu encrypt report.pdf --owner-password owner --deny-copy --deny-modify

# Inspect an existing protected document (no output written).
mpdfu permissions protected.pdf --password open

# Re-enable copying and keep everything else.
mpdfu permissions protected.pdf --password owner --allow-copy

# Change both passwords.
mpdfu encrypt protected.pdf --password old --user-password new-open \
    --owner-password new-owner

# Remove protection (the output opens without a password).
mpdfu decrypt protected.pdf --password open
```

Behaviour:

- Default outputs follow the naming policy: `<stem>-encrypt.pdf`,
  `<stem>-decrypt.pdf`, `<stem>-permissions.pdf` (relocated by
  `--out-dir`). Inputs are never modified: an explicit `--out` naming the
  input is refused even with `--overwrite --yes`.
- Existing outputs are refused with exit `6` unless `--overwrite`.
  `--yes` never enables overwriting. `--dry-run` reports planned outputs
  and writes nothing.
- Writes are atomic: bytes are fully prepared in memory, staged next to
  the target with user-only permissions on POSIX, and renamed into place,
  so a failure or cancellation leaves no partial output and no plaintext
  temporary file.
- Exit codes: `0` success, `2` usage (including conflicting permission
  flags and `permissions`/`decrypt` on an unencrypted input), `3` missing
  input, `4` password required or incorrect, `5` unsupported/corrupt
  input, `6` output collision, `8` cancelled, `9` internal error.
- `--json` puts the result described by
  [`schemas/security-result.json`](../crates/mpdfu-cli/schemas/security-result.json)
  in the envelope's `result`; it contains permission names and booleans,
  never passwords or keys.

## Changing and removing protection

`encrypt` accepts an already protected input when the current password is
supplied; the output is re-encrypted from the decrypted content with the
new passwords and permissions. `permissions` updates the flags of a
protected document, and `decrypt` writes a password-free copy. After a
password change the old password no longer opens the output; after
`decrypt` no password is needed and no permission restriction remains.

With an owner password you have full access; with the open password the
document's permissions apply. Because the tool re-writes the file from the
decrypted content, holding any valid password is enough to change the
protection - this matches the PDF security model, where permissions are
advisory. Use it only on documents you are entitled to modify.

## No cracking

A protected input without a password stops with the password error
(exit `4`) and a clear request for the password. A wrong password is also
exit `4`. There is no dictionary attack, no password recovery, no
permission bypass, no attempt loop, and no fallback guessing anywhere in
the code path; the only password candidates are the ones you supply.
Passwords are never recovered from the file, and an owner password is
never derived from a user password.

## GUI workflow

The Security & Signing screen mirrors the CLI:

1. Choose the input document and enter its current password (masked).
2. **Inspect** shows the protection status (encrypted, `/V`/`/R`) and the
   current permission checkboxes.
3. Set a new open/owner password and tick the permissions you want.
4. **Encrypt** (new protection from the all-allowed base), **Update
   permissions** (after an inspection), or **Remove protection** (needs
   the explicit confirmation checkbox).
5. Output path/folder, overwrite, and dry-run work like the other screens;
   the operation runs as a background job with progress and cancel.

Password fields are masked, every string comes from the string bundle,
and all controls are keyboard reachable with accessible names.

## Limits and non-goals

- Certificate-based (public-key) encryption, hardware tokens, smart
  cards, and password hints are not supported.
- Signatures are a separate workflow (`sign`, `verify`, `clear` are not
  implemented in this build); encryption here does not sign.
- Only the standard password security handler is supported; documents
  using another security handler are rejected as unsupported.
- Legacy RC4/AES-128 documents can be read but not written; re-encrypting
  them with this tool produces AES-256 output.
- There is no network access at any point: no telemetry, no online
  password checking, no certificate fetching.
