# Signing, verification, and certificates

`my-pdf-utils` creates and checks **PAdES Baseline B** digital signatures
entirely offline. A signature is a real cryptographic CMS container over the
PDF's byte ranges - never a placeholder - produced from certificates you
import or generate locally.

Everything in this guide is local: no timestamp authority, no online
certificate status, no hardware token. Those limits are spelled out at the
end and shown in the application.

## Supported formats and algorithms

| Item | Supported |
| --- | --- |
| Certificates | X.509 v3, PEM (`CERTIFICATE`) or PKCS#12 (`.p12`/`.pfx`) |
| Private keys | PKCS#8 (`PRIVATE KEY`, optionally `ENCRYPTED PRIVATE KEY`), PKCS#1 (`RSA PRIVATE KEY`), SEC1 (`EC PRIVATE KEY`) |
| PKCS#12 encryption | classic SHA-1/3DES and SHA-1/RC2-40 bags, and modern PBES2 (AES-CBC + PBKDF2) |
| Signing keys | RSA (PKCS#1 v1.5) and ECDSA over NIST P-256 |
| Digests | SHA-256 for signing; SHA-256/384/512 verified |
| Signature form | detached CMS `SignedData`, `/SubFilter /ETSI.CAdES.detached` |

RSA keys must be at least 2048 bits; generated keys default to 2048 (4096 is
the maximum accepted). ECDSA support is P-256; other curves are reported as
unsupported rather than signed incorrectly.

## Certificates

### Importing

- **PKCS#12** - `--pkcs12 <FILE>` with `--pkcs12-password <PW>` (`--cert-password`
  is an alias). The bundle's certificate chain and private key are read
  together; a wrong password or corrupt bundle is a clear password/unsupported
  error. Unsupported bundle encryption is reported as such, never as a wrong
  password.
- **PEM pair** - `--cert <PEM> --key <PEM>`; an encrypted PKCS#8 key takes
  `--key-password <PW>`. The certificate file may hold the whole chain: the
  leaf is found by matching the private key's public key.

### Generating a self-signed certificate

`--generate-self-signed` creates a key and certificate and stores them in the
protected key store. Defaults:

- Key: RSA-2048 (`--key-algorithm ecdsa-p256` for ECDSA, `--key-bits` for RSA).
- Validity: 365 days (`--valid-days`, 1 to 3650).
- Subject fields: `--subject-cn` (required), `--subject-o`, `--subject-ou`,
  `--subject-c`, `--subject-st`, `--subject-l`, `--subject-email`.
- Extensions: basic constraints CA=false (an end-entity signing certificate),
  key usage digital signature + non-repudiation, subject and authority key
  identifiers.

### The protected key store

Imported and generated identities live in an encrypted file key store: each
entry is AES-256-GCM sealed with an Argon2id-derived key from your passphrase,
written atomically, and (on Unix) restricted to the owning user. On Windows
the directory sits under the per-user configuration area and inherits its
user-only ACL. Nothing is written in plaintext: no private key, no passphrase,
no temporary key file. The store is opened with `--keystore <DIR>` and
`--keystore-passphrase <PW>` (or the GUI passphrase field); every operation on
it needs the passphrase, and a wrong passphrase or tampered entry fails with a
password error.

An OS credential-store backend is a documented extension seam of the runtime's
key-store trait; this build ships the encrypted-file backend.

```sh
# list / export / delete stored certificates (public metadata and chain only)
mpdfu sign --keystore keys --keystore-passphrase '<pw>' --list-certificates
mpdfu sign --keystore keys --keystore-passphrase '<pw>' \
      --export-certificate 'My Signer' --out trust.pem
```

## Signing

`mpdfu sign` appends an incremental update to the PDF: the original bytes and
every earlier revision (including earlier signatures) stay untouched. The
signature dictionary carries `/Filter /Adobe.PPKLite`,
`/SubFilter /ETSI.CAdES.detached`, a correctly computed `/ByteRange`, a
zero-padded `/Contents` hex placeholder, the local `/M` date, and the
`/Name`, `/Reason`, and `/Location` entries.

The CMS signed attributes are `content-type` (`id-data`), `message-digest`
(SHA-256 over the byte ranges), `signing-time` (from the local clock), and
`signing-certificate-v2` (ESS certificate hash), with the signer certificate
and chain embedded. RSA signs PKCS#1 v1.5; ECDSA uses the DER signature form.
A signature is checked by the tool itself before it is written.

### Visible and invisible signatures

- Invisible (default): the field has a zero rectangle and no appearance; it is
  fully verifiable.
- Visible: `--visible` (implied by `--rect`) draws an appearance stream with
  the signer name, reason, location, date, and an optional label line and
  image. `--page` selects the page; `--rect X,Y,W,H` the box (default: bottom
  right of the page).

Text in appearances uses the WinAnsi repertoire: characters outside it
(including most non-Latin scripts) are drawn as `?`. The signature itself is
unaffected - only the visible appearance is.

### Multiple signatures

Signing an already signed file appends another revision and a new
`SignatureN` field. Verification checks each signature over its own revision
and reports whether later revisions are themselves signed (`updated-after-
signing`) or unsigned changes (`modified-after-signing`). Earlier signatures
stay cryptographically verifiable.

### Encrypted inputs

A protected input is opened with the usual document password (`--password`,
`MPDFU_PASSWORD`, `--password-stdin`, or the GUI field). Because the signed
output must contain the exact final bytes, the output of signing an encrypted
input is written unencrypted; the command warns about it. Sign first, then
distribute - re-encrypting after signing would invalidate the signature.

## Verification and trust

`mpdfu verify` checks, for every signature: the `/ByteRange` bounds, the
SHA-256 message digest over the covered bytes, the CMS signature over the
signed attributes, the ESS certificate hash, certificate validity, local
revocation data, trust against your anchors, and whether anything changed
after the signed revision.

Trust is local and explicit. Embedded certificates are used to build the
chain, but a signature is **trusted** only when the chain reaches a trust
anchor you supply with `--trust <PEM-or-DIR>` (repeatable). An OS trust-store
backend is a documented seam, not implemented here. Revocation is a local JSON
file (`--revocation`) listing revoked serial numbers or SHA-256 fingerprints:

```json
{ "revoked": ["1F4083A79458D84DE0D9EFB8E155BBB7",
              "34901767566C67FC9E16F8977CB2FB0ECE484F216533736F777E88956038C90C"] }
```

### Status vocabulary (shared by JSON and the GUI)

| Field | Values |
| --- | --- |
| `integrity` | `valid`, `invalid` |
| `trust` | `trusted`, `untrusted` |
| `certificate` | `certificate-valid`, `certificate-expired`, `certificate-not-yet-valid`, `certificate-revoked`, `certificate-unknown` |
| `modification` | `intact`, `updated-after-signing`, `modified-after-signing` |

The JSON result also reports the signer subject/issuer/serial, validity
window, signing time (labelled `local-clock`), digest and signature
algorithms, chain subjects, message-digest and signature booleans, and a
detail line for failures.

### Exit codes

- `0` - verification completed, every signature valid **and** trusted.
- `1` - verification completed with a negative result (invalid/tampered,
  expired, untrusted, revoked locally, or modified after signing). The error
  message lists each signature with the vocabulary above.
- `2`/`3`/`4`/`5`/`9` - usage, missing input, password, corrupt input, or
  internal failure, per the CLI contract.

## Clearing signatures

`mpdfu clear` removes selected (`--signature <INDEX|NAME>`) or all (`--all`)
signature fields, their widget annotations, and signature dictionaries, then
rewrites the document. It refuses to run without explicit confirmation:
`--yes` in the CLI, or the confirmation checkbox in the GUI. The output
contains no signature objects, and a later `verify` reports that no
signatures are present (exit `1`). The action is logged locally through the
runtime logger without secrets or document content.

## CLI examples

```sh
# sign with a generated, stored certificate
mpdfu sign report.pdf --generate-self-signed --subject-cn 'Ada Lovelace' \
      --subject-o 'Example' --keystore keys --keystore-passphrase '<pw>' \
      --visible --reason 'Approved' --location 'Berlin'

# sign with an imported PKCS#12 bundle (imported into the store first)
mpdfu sign report.pdf --pkcs12 identity.p12 --pkcs12-password '<pw>' \
      --keystore keys --keystore-passphrase '<pw>'

# sign with a stored certificate
mpdfu sign report.pdf --keystore keys --keystore-passphrase '<pw>' \
      --cert-label 'Ada Lovelace' --out report-signed.pdf

# verify against a local trust anchor
mpdfu verify report-signed.pdf --trust trust.pem --json

# remove every signature
mpdfu clear report-signed.pdf --all --yes --out report-cleared.pdf
```

Document passwords are global flags (`--password`, `MPDFU_PASSWORD`,
`--password-stdin`). Certificate and key-store passwords are verb-specific
and are never echoed in output, JSON, or errors. Like any command-line value
they are visible in the process argument list - prefer the GUI or a shell
that does not record history when that matters.

## GUI workflow

The Security & Signing screen has three tabs: **Protection** (the encryption
and permission tools), **Sign**, and **Verify**.

- **Sign**: choose the key-store folder and passphrase; import a PKCS#12
  bundle, generate a self-signed certificate, or pick a stored label (list and
  delete are next to it). Set input/output, page and rectangle (or clear the
  visible checkbox), reason, location, and signer name, then sign. The job
  runs in the background with progress and cancel.
- **Verify**: enter the document, optional password, trust anchor path(s),
  and optional revocation file; the panel lists every signature with the same
  status vocabulary as the JSON report.
- **Clear**: confirm the destruction warning, choose all or specific
  signatures, and clear.

Every visible string comes from the string bundle; controls are keyboard
reachable and carry accessibility names.

## Security model and limitations

- **Local clock, no trusted timestamp.** The signing time comes from this
  computer's clock and is labelled as locally derived. There is no RFC 3161
  timestamp authority, so a signature proves the bytes were signed with the
  key - not when.
- **No online validation.** No OCSP responder or CRL is fetched; revocation
  is only what you put in the local revocation file. No long-term validation
  (LTV) data is embedded.
- **No hardware tokens.** Smart cards, PKCS#11 modules, and OS key stores are
  not used; keys live in the protected file store.
- **Advisory protection.** Encryption and permissions are advisory against
  cooperative viewers; a signature protects integrity and origin only as far
  as the key and the trust anchor are trustworthy.
- **Trust is yours.** Certificates embedded in a file are not trusted by
  themselves; an untrusted but cryptographically valid signature is reported
  as `untrusted`.
- **Non-Latin appearances.** Only WinAnsi text renders in the visible
  appearance; the signature payload is unaffected.
- **Incremental growth.** Every signature appends a revision; file size grows
  by roughly the reserved CMS space.
