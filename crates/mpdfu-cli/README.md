# `mpdfu` command-line contract

`mpdfu` is the offline command-line frontend for my-pdf-utils. This
document is the public contract shared by every verb: the grammar,
global flags, JSON output, exit codes, password handling, and output
safety rules. Per-verb behaviour lands in the domain crates (see
"Recipe for feature workers" below); until a verb is implemented it is
registered in help and the grammar, and running it exits `2` with a
clear "not implemented yet" message. The pages verbs (`inspect`,
`merge`, `split`, `extract`, `rotate`, `mix`), the editing Insert verbs
(`watermark`, `header-footer`, `page-numbers`, `insert`, `flatten`), the
editing size/quality verbs (`compress`, `redact`), the forms verb (`form`),
and the security verbs (`encrypt`, `decrypt`, `permissions`, `sign`,
`verify`, `clear`), the OCR verbs (`ocr`, `langpack`), and the Create verbs
(`image2pdf`, `scan`) are implemented in this build; the remaining verbs are
registered stubs. See [../../docs/create.md](../../docs/create.md) for image
layout, scanner backends, OCR-assisted creation and examples.

## Usage

```
mpdfu [--json] [--out-dir <DIR>] [--overwrite] [--dry-run] [--yes]
      [--quiet | --verbose] [--deterministic]
      [--password <PASSWORD> | --password-stdin]
      <COMMAND> [ARGS]...
mpdfu --help            # root help: all commands, global flags, exit codes
mpdfu <COMMAND> --help  # per-command help
mpdfu --version         # version and build information
```

Global flags may appear **before or after** the command
(`mpdfu --json inspect a.pdf` and `mpdfu inspect a.pdf --json` are
equivalent). Global flag names are reserved: verb-specific flags must
not reuse them. Use `--` to pass a following token verbatim as a
positional argument instead of a flag. Value flags accept both
`--out-dir out` and `--out-dir=out`.

Running `mpdfu` with no command is a usage error (exit `2`): human
mode prints the root help to stderr, `--json` mode prints the error
envelope to stdout.

## Commands

| Command | Domain | Status |
| --- | --- | --- |
| `inspect`, `merge`, `split`, `extract`, `rotate`, `mix` | pages | implemented |
| `image2pdf`, `scan` | conversion | implemented |
| `convert` | conversion | implemented |
| `ocr`, `langpack` | ocr | implemented |
| `watermark`, `header-footer`, `page-numbers`, `insert`, `flatten` | editing | implemented |
| `compress`, `redact` | editing | implemented |
| `form` | forms | implemented |
| `encrypt`, `decrypt`, `permissions`, `sign`, `verify`, `clear` | security | implemented |
| `batch` | batch | implemented |

The machine-readable grammar (verbs, domains, usage placeholders,
global flags, exit codes, password precedence) is committed as
[`cli-grammar.json`](cli-grammar.json) and checked against the parser
and registrations by tests, so unapproved verb or flag changes fail
CI. Per-verb help is generated from the same registrations.

### `inspect`

```
mpdfu inspect <INPUT> [--password <PASSWORD>] [--json] [--dry-run]
```

Prints page count, per-page sizes/boxes/rotation, PDF version,
encryption status, signature presence, annotation and form-field
inventory, outlines, embedded files, and metadata. Text mode prints
the human report; `--json` puts the full document-info object in the
envelope `result`. `--dry-run` is accepted and has no effect beyond a
warning — inspection never writes files. `--out-dir`/`--overwrite`
are accepted as global flags and ignored (there are no outputs).

### Page ranges

`merge`, `split`, `extract`, `rotate`, and `mix` share one 1-based range
syntax: `1-3,5,8-10,last`, `all`, and open-ended `4-`/`4-last`. Repeated pages
are allowed where the operation keeps them (`merge` imports the page again,
`rotate` rotates it once) and rejected where the output cannot represent
them (`extract` in single-output mode).

### `merge`

```
mpdfu merge <INPUT>... [--pages <RANGE>]... [--out <STEM>]
      [--blank-pages <N>]... [--blank-size letter|a4|WxH]
      [--outlines keep|drop|prefix]
      [--form-collisions rename|drop|fail]
```

Combines inputs in command order; each `--pages` applies to the preceding
input. `--blank-pages N` inserts N blank pages at that point of the sequence
(size from `--blank-size`, default US Letter). The output is
`<first-input-stem>-merge.pdf` (or `<STEM>-merge.pdf` with `--out`), placed
beside the first input or in `--out-dir`.

- `--outlines keep` (default) retargets every source bookmark at its merged
  page; `drop` removes them; `prefix` keeps them with the source file stem
  prepended to each title.
- `--form-collisions rename` (default) keeps all AcroForm fields and gives
  duplicates unique names; `drop` removes the interactive form (and its
  widget annotations); `fail` exits `5` with the colliding names and writes
  nothing.
- Document information metadata comes from the first input; the outcome
  warns about it.

### `split`

```
mpdfu split <INPUT> (--at <PAGES> | --every <N> | --target-size <SIZE>
      | --bookmark-level <N> [--bookmark-regex <REGEX>]) [--out <STEM>]
```

Exactly one mode. `--at` starts a new part at each listed page. `--every`
uses fixed-size parts. `--target-size` accepts bytes or `KB`/`KiB`/`MB`/`MiB`
(1 KB = 1024 bytes) and fills each part until adding the next page would
exceed the target: it is approximate, a single page larger than the target
forms its own part (smallest-page slack), and the JSON result reports the
actual byte size of every part. `--bookmark-level` starts a part at every
bookmark of that exact level, optionally only titles matching
`--bookmark-regex` (an invalid regex exits `2`). Parts are named
`<stem>-split-001.pdf`, `-002`, … and every planned name is collision-checked
before the first write.

### `extract`

```
mpdfu extract <INPUT> --pages <RANGE> [--separate] [--out <STEM>]
```

One combined output in the given order, or with `--separate` one output per
continuous ascending series (`1-3,7,9-11` → three files), named
`<stem>-extract-001.pdf`, … Outlines and form fields of the selected pages
are preserved and retargeted.

### `rotate`

```
mpdfu rotate <INPUT>... --angle <DEG> [--pages <RANGE>]... [--mode absolute|delta]
```

Rotates every input to its own `<stem>-rotate.pdf`. `--angle` must be a
multiple of 90. `--mode absolute` (default) sets the page rotation to the
angle; `delta` adds it to the current rotation. `--pages` applies to the
preceding input and defaults to all pages.

### `mix`

```
mpdfu mix <INPUT> <INPUT>... [--pages <RANGE>]... [--reverse] [--out <STEM>]
```

Interleaves two or more documents round-robin (page 1 of each input, then
page 2 of each, …); shorter inputs simply stop contributing and the
remainder is appended in order. `--reverse` reverses each input's pages
first. Output: `<first-input-stem>-mix.pdf` (or `<STEM>-mix.pdf`).

### `form`

```
mpdfu form <SUBCOMMAND> [ARGS]...
```

Inspects and edits standard `AcroForm` fields. `mpdfu form help` lists the
subcommands and `mpdfu form help <SUBCOMMAND>` documents one of them.
Value-bearing fields (text, checkbox, radio group, combo box, list box)
can be filled; push buttons carry a declared action instead of a value,
and signature fields are preserved for the signing workflow (signing is
not part of this build).

```
mpdfu form inspect <INPUT>
mpdfu form fill <INPUT> --set <NAME=VALUE>... [--flatten [--annotations]] [--out <PATH>]
mpdfu form export <INPUT> --format fdf|xfdf|json|csv [--data-out <PATH>]
mpdfu form import <INPUT> --data <FILE> [--format fdf|xfdf|json|csv]
      [--on-mismatch skip|fail] [--out <PATH>]
mpdfu form reset <INPUT> [--field <NAME>]... [--out <PATH>]
mpdfu form flatten <INPUT> [--annotations] [--out <PATH>]
mpdfu form create <INPUT> --name <NAME> --type <TYPE> --page <N> --rect X,Y,W,H [...]
mpdfu form edit <INPUT> --field <NAME> [PROPERTY FLAGS] [--out <PATH>]
mpdfu form delete <INPUT> --field <NAME>... [--out <PATH>]
mpdfu form tab-order <INPUT> --order NAME,NAME,... [--page <N>] [--out <PATH>]
```

- `inspect` reports field names, types, values, properties, per-page and
  document tab order, XFA status, and warnings as text or JSON.
- `fill` sets values; repeat `--set` for one field to fill a multi-select
  list. `--flatten` converts the form to static page content afterwards
  (destructive; `--annotations` also flattens non-widget annotations).
- `export`/`import` exchange field data. JSON and CSV carry field names;
  the name-to-value mapping is documented in
  [docs/forms.md](../../docs/forms.md). `import` reports data fields
  absent from the document and document fields absent from the data with
  counts; `--on-mismatch fail` exits `2` before writing anything, the
  default `skip` applies the matching fields.
- `reset` restores `/DV` defaults for all fields or the named subset.
- `create`/`edit`/`delete`/`tab-order` author fields: position/size,
  properties, names, and the tab sequence. `--rect` is
  `X,Y,WIDTH,HEIGHT` in points and `--color` is `R,G,B` in `0.0..=1.0`.

Default outputs are deterministic: `<stem>-form.pdf` for edits,
`<stem>-flatten.pdf` for `flatten`, and `<stem>-form.<ext>` for data
exports. Inputs are never modified; an explicit `--out` naming the input
is refused even with `--overwrite --yes`. The JSON `result` shape is
described by [`schemas/form-result.json`](schemas/form-result.json).

### Offline OCR: `ocr`, `langpack`

OCR runs entirely locally: a separate open-source helper executable is
invoked with an explicit argv (never a shell), and language data is read from
a local directory. There is no download, telemetry, or network call. The
full guide is [docs/ocr.md](../../docs/ocr.md).

```
mpdfu ocr <INPUT> [--pages <RANGE>] [--lang <CODE>]... [--dpi <N>]
       [--orientation auto|on|off] [--deskew auto|on|off]
       [--helper <PATH>] [--helper-sha256 <HEX>] [--tessdata <DIR>]
       [--config-dir <DIR>] [--out <PATH>]
mpdfu langpack install --dir <LOCAL-DIR> [--lang <CODE>]... [--config-dir <DIR>]
mpdfu langpack list [--config-dir <DIR>]
mpdfu langpack remove <CODE>... [--config-dir <DIR>]
mpdfu langpack help
```

- `--pages` uses the shared 1-based range syntax. Only selected pages receive
  a text layer; other pages' content streams are left as they were.
- English (`eng`) works offline by default. An explicit `--lang` **replaces**
  that default (the GUI language field does the same), so `--lang fra`
  recognises French only. Additional languages must already exist as local
  `.traineddata` files installed with `langpack install --dir`; packs are
  validated and copied atomically into `<config-dir>/tessdata`, and the next
  `ocr` run reads them from there. A requested language that is installed
  nowhere is a clear usage error (exit `2`) — never a silent English
  fallback.
- `--helper` / `--tessdata` (or `MPDFU_TESSERACT` / `TESSDATA_PREFIX`) select
  a local helper and data directory for portable installs and tests. A
  missing, unstartable or checksum-mismatched helper is a clear usage error,
  never a silent fallback.
- `--orientation`/`--deskew` accept `auto` (correct significant skew and
  quarter-turn orientation), `on` (always run the correction pass), and
  `off` (leave geometry untouched; a sideways page is skipped instead of
  being filled with unreadable words).
- Outputs follow the naming policy (`<stem>-ocr.pdf`) and are **always PDFs**
  — `mpdfu ocr photo.png` writes `photo-ocr.pdf`. They are written atomically
  and never modify the input. `--dry-run` plans the output without starting
  the helper. Encrypted inputs use the global password sources; outputs are
  unencrypted and warn about it.
- The JSON `result` shape is described by
  [`schemas/ocr-result.json`](schemas/ocr-result.json) and
  [`schemas/langpack-result.json`](schemas/langpack-result.json).

### `batch`

`batch` applies one non-interactive verb to a queue of documents. It is a
generic runner: it launches the **local** `mpdfu` executable with an explicit
argv (never a shell or command string), reads the child's `--json` envelope,
and commits each item's outputs atomically. The batch domain does not link any
feature domain or frontend. The full offline guide is
[docs/batch.md](../../docs/batch.md).

```
mpdfu batch --operation <VERB> --input <PATH>... [--arg <TOKEN>]...
       [--input-list <FILE>] [--input-add <PATH>] [--stop-on-error]
       [--report <PATH>] [--report-format json|text]
       [--cli-bin <PATH>] [--cancel-file <PATH>]
```

- `--operation` (or `--verb`) names the verb to apply. Every implemented
  single-input verb works; registered stubs run and record a per-item
  `unsupported` outcome (exit `7`) with an actionable message.
- `--input` starts a new item; repeat it for each document. `--input-add`
  appends another input to the current item (needed by the multi-input verbs
  `merge` and `mix`). `--input-list <FILE>` reads one input path per line
  (`#` comments and blank lines ignored).
- `--arg <TOKEN>` appends one verb-specific argv token to the per-item
  template, in order. Tokens are never split on whitespace and never pass
  through a shell. A token that is exactly `{input}` expands to the item's
  inputs and **must be the last template token**; `{stem}`, `{filename}`,
  `{dir}`, and `{index}` are also expanded as standalone tokens, and `{{`/`}}`
  produce literal braces. Any other token (including a footer containing
  `{page}`) is forwarded verbatim to the child verb. Explicit `--out` and
  `--data-out` tokens are refused so every write stays in the staging area.
- The global flags apply as usual: `--out-dir` relocates final outputs,
  `--overwrite` permits replacing them, `--dry-run` plans without writing,
  `--json` selects the envelope, `--quiet`/`--verbose` control stderr,
  `--deterministic` fixes timestamps, and the password sources are forwarded
  to children through the environment (never argv or logs).
- Without `--out-dir`, all batch outputs go beside the first queued input,
  even when later inputs come from other directories.
- `--stop-on-error` stops after the first failed item; the default continues.
  `--report <PATH>` writes a local atomic JSON (default) or text report.
  `--cli-bin`/`MPDFU_CLI_BIN` select the executable; `--cancel-file` requests
  cooperative cancellation while the file exists.

Final outputs are named `<index padded>_<child-output-name>` (for example
`001_report-rotate.pdf`), so identical stems from different directories remain
distinct and repeated runs with the same inputs are deterministic. Each item
is staged separately; a failed or cancelled item commits nothing and removes
its partial work, and inputs are never modified.

Exit codes: `0` all items succeeded, `7` the batch finished with item failures
(or unsupported verbs), `8` cancelled, `2` a bad spec or missing executable,
`9` fatal setup/internal errors. With `--json`, stdout still contains exactly
one envelope; a completed run with failures/cancellation sets `ok: false`,
the corresponding exit code, and a structured entry in `errors`, while keeping
the full per-item report under `result.report`
([schema](schemas/batch-result.json)). Progress and per-item lines go to
stderr at least once a second.

### Compression and redaction: `compress`, `redact`

These two editing verbs share one engine and one set of safety rules (full
guides: [docs/compress.md](../../docs/compress.md) and
[docs/redact.md](../../docs/redact.md)).

```
mpdfu compress <INPUT> [--profile screen|ebook|printer|custom]
       [--dpi <24..1200>] [--quality <10..100>] [--out <PATH>]
mpdfu redact <INPUT> (--rect PAGE,X,Y,W,H | --page <N> --rect X,Y,W,H)...
       [--dpi <24..600>] [--yes] [--out <PATH>]
```

- `compress` profiles: `screen` (150 dpi, JPEG quality 60), `ebook`
  (300 dpi, quality 78), `printer` (lossless stream cleanup, no
  downsampling), `custom` (both knobs required). `--dpi`/`--quality`
  without `custom` are a usage error (`exit 2`), as are out-of-range
  values. Page count, text, outlines, forms, annotations, metadata and
  attachments are preserved; anything unavoidable is listed in `warnings`.
  Vector-only documents report their honest size delta (which can be
  positive).
- `redact` removes content rather than covering it. Rectangles are
  `PAGE,X,Y,W,H` in PDF points (origin bottom-left); a four-value
  `--rect` uses the most recent `--page`. At least one rectangle is
  required and it must lie inside its page (exit `2`). Redaction is
  destructive: annotations, attachments, document metadata, outlines,
  forms and optional-content layers are scrubbed document-wide, and text
  on redacted pages is rasterised (no longer searchable). Unredacted
  pages keep their text.
- `redact` refuses to write without `--yes`; `--dry-run` needs no
  confirmation. `--yes` never enables overwriting. Both verbs write
  `<stem>-compress.pdf` / `<stem>-redact.pdf` by default, refuse an
  existing output without `--overwrite` (exit `6`), never mutate the
  input, and write atomically. Encrypted inputs use the global password
  sources; outputs are unencrypted and warn about it.
- `--json` puts the result described by
  [`schemas/compress-result.json`](schemas/compress-result.json) or
  [`schemas/redact-result.json`](schemas/redact-result.json) in the
  envelope's `result`, including exact before/after byte sizes, the
  signed delta and the ratio. Cancellation is exit `8`.

Examples:

```sh
mpdfu compress report.pdf --profile ebook
mpdfu compress report.pdf --profile custom --dpi 200 --quality 70 --out small.pdf
mpdfu --json compress report.pdf --profile printer
mpdfu redact contract.pdf --rect 1,72,600,300,120 --yes
mpdfu redact contract.pdf --page 2 --rect 40,700,200,40 --rect 40,600,200,40 \
       --yes --dry-run
mpdfu redact protected.pdf --password open --rect 1,0,0,200,200 --yes --overwrite
```

### Security: `encrypt`, `decrypt`, `permissions`

These verbs manage PDF protection (full guide:
[docs/encryption.md](../../docs/encryption.md)). New protection is always
written with the standard security handler using AES-256 (PDF 2.0, `/V 5`,
`/R 6`, crypt filter `AESV3`), an independent open (user) password and owner
password, and an explicit permission set.

```
mpdfu encrypt <INPUT> [--out <PATH>] [--user-password <PW>]
      [--owner-password <PW>] [--allow-<PERM> | --deny-<PERM>]...
mpdfu decrypt <INPUT> [--out <PATH>]
mpdfu permissions <INPUT> [--out <PATH>] [--user-password <PW>]
      [--owner-password <PW>] [--allow-<PERM> | --deny-<PERM>]...
```

- The **current** password of the input is the global document password
  (`--password`, `MPDFU_PASSWORD`, or `--password-stdin`, in that
  precedence). A protected input without it exits `4`; a wrong one also
  exits `4`. There is no cracking, guessing, or attempt loop.
- `encrypt` writes AES-256 output named `<stem>-encrypt.pdf`. It accepts a
  plain input and an already protected one (opened with the current
  password). A new password that is omitted defaults to the current
  password for protected inputs and to empty for plain inputs; an omitted
  owner password follows the user password. Empty passwords are allowed:
  an empty user password means the output opens without a password (the
  permission restrictions then depend on viewer cooperation), and an empty
  owner password falls back to the user password. At least one non-empty
  password or one restriction is required.
- `permissions` without permission flags inspects the protection of an
  encrypted input (V/R, permission names, raw `/P`) and writes nothing.
  With flags it re-encrypts to `<stem>-permissions.pdf` with the changed
  flags; omitted new passwords default to the current password. An
  unencrypted input is a usage error pointing at `encrypt`.
- `decrypt` writes a password-free copy named `<stem>-decrypt.pdf`; the
  output has no permission restrictions. An unencrypted input is a usage
  error.
- Permission flags are `--allow-<PERM>` and `--deny-<PERM>` with `PERM`
  one of `print`, `modify`, `copy`, `annotate`, `fill-forms`, `assemble`,
  `high-quality-print`; `extract` is an alias of `copy` (the PDF
  permission model has one extraction bit). Conflicting flags for the same
  permission exit `2`. Reserved permission bits are always written
  correctly (set bit = allowed) and the accessibility bit stays allowed.
- Inputs are never modified: an explicit `--out` naming the input is
  refused even with `--overwrite --yes`, and every write is atomic with a
  restrictive staged file, so a failure leaves no partial or plaintext
  temporary output.
- New passwords passed as `--user-password`/`--owner-password` are visible
  in the process argument list, like any command-line value; the current
  password can use the safer stdin/environment sources above.
- The JSON `result` shape is described by
  [`schemas/security-result.json`](schemas/security-result.json).

### Signing: `sign`, `verify`, `clear`

These verbs create and check local PAdES Baseline B signatures (full
guide: [docs/signing.md](../../docs/signing.md)). Everything is offline:
no timestamp authority, no online certificate status, no hardware tokens.

```
mpdfu sign <INPUT> (--pkcs12 <FILE> [--pkcs12-password <PW>]
      | --cert <PEM> --key <PEM> [--key-password <PW>]
      | --keystore <DIR> --keystore-passphrase <PW>
        (--cert-label <LABEL> | --generate-self-signed [SUBJECT FLAGS]))
      [--field <NAME>] [--visible [--page <N>] [--rect X,Y,W,H]
      [--image <FILE>] [--label <TEXT>] | --invisible]
      [--reason <TEXT>] [--location <TEXT>] [--name <TEXT>] [--out <PATH>]
mpdfu sign --keystore <DIR> --keystore-passphrase <PW>
      (--list-certificates | --export-certificate <LABEL> --out <PEM>)
mpdfu verify <INPUT> [--trust <PEM>]... [--revocation <JSON>]
mpdfu clear <INPUT> (--all | --signature <INDEX|NAME>)... --yes [--out <PATH>]
```

- `sign` appends an incremental update, so earlier revisions and earlier
  signatures stay byte-identical. The default output is `<stem>-sign.pdf`.
  `--visible` draws the appearance (name, reason, location, date, optional
  label and image); the default is invisible. Generated self-signed
  certificates (RSA-2048 or ECDSA P-256, 365 days by default) and imported
  identities are stored only in the passphrase-protected key store.
- `verify` exits `0` only when every signature is cryptographically valid
  **and** trusted against `--trust` anchors; a completed negative result
  (invalid, untrusted, expired, revoked locally, modified after signing)
  exits `1`. The JSON report uses the status vocabulary documented in
  [docs/signing.md](../../docs/signing.md).
- `clear` removes selected or all signature fields, widgets, and
  dictionaries. It requires `--yes` (or the GUI confirmation checkbox) and
  writes `<stem>-clear.pdf` by default; the output contains no signature
  objects.
- Certificate/key-store passwords are verb-specific flags and never appear
  in output or errors. The document password is the global `--password`
  source. Signed outputs of encrypted inputs are unencrypted (signatures
  must cover the final bytes).
- The JSON `result` shape of `sign`/`clear` is described by
  [`schemas/signing-result.json`](schemas/signing-result.json); `verify`'s
  positive result carries the verification report, and a negative result is
  the `verification-negative` error envelope.

### Insert tools: `watermark`, `header-footer`, `page-numbers`, `insert`, `flatten`

These five verbs share one engine and one set of conventions (full guide:
[docs/insert.md](../../docs/insert.md)):

- `<INPUT>...` accepts several documents: a **batch** applies identical
  settings to each and writes one output per input. One failed document in a
  batch makes the run exit `7` after the others finish.
- `--pages <RANGE>` selects pages with the shared 1-based syntax
  (`1-3,5,last`, `all`); omitting it selects every page. Overlay tools
  target exactly the selected pages and nothing outside them.
- `--out <PATH>` names one output and is only allowed with one input;
  otherwise outputs follow the naming policy
  (`<stem>-watermark.pdf`, `<stem>-header-footer.pdf`,
  `<stem>-page-numbers.pdf`, `<stem>-insert.pdf`, `<stem>-flatten.pdf`),
  relocated by `--out-dir`.
- `--flatten` on an insert-producing verb bakes the dynamic content it
  touched (links, form fields) after the operation. Overlay text and images
  are ordinary page content already.
- `--preset <NAME>` starts from saved settings (explicit flags override
  them), `--save-preset <NAME>` stores the final settings, and every
  successful non-dry run records the settings in the recent list.
  `--config-dir <DIR>` overrides where presets and history live. Presets
  never contain passwords.
- Template placeholders: `{page}`, `{pages}`, `{date}`, `{date:%Y-%m-%d %H:%M}`,
  `{filename}`, `{stem}`, `{title}` (header/footer); `{page}` and `{pages}`
  (page numbers). `{{` and `}}` write literal braces; unknown placeholders
  stay verbatim.
- Text uses standard Type 1 fonts with `WinAnsi` coverage: characters
  outside it are drawn as `?` and reported as a warning. Links are standard
  URI annotations and open only when clicked in a viewer, through the
  operating system's browser - the software itself never connects to the
  network.

#### `watermark`

```
mpdfu watermark <INPUT>... (--text <TEXT> | --image <FILE>) [--pages <RANGE>]
      [--position <PRESET>] [--x <N> --y <N>] [--size <N>] [--opacity <0..1>]
      [--rotation <DEG>] [--font <NAME>] [--color R,G,B] [--scale <0..1>]
      [--flatten] [--out <PATH>] [--preset <NAME>] [--save-preset <NAME>]
```

Stamps text or a PNG/JPEG image on the selected pages. Positions:
`top-left`, `top-center`, `top-right`, `middle-left`, `center` (default),
`middle-right`, `bottom-left`, `bottom-center`, `bottom-right`, or an
absolute anchor with `--x`/`--y` (both required). Fonts: `helvetica`
(default), `helvetica-bold`, `helvetica-oblique`, `times`, `times-bold`,
`times-italic`, `courier`, `courier-bold`. `--rotation` is
counter-clockwise degrees (default 45 for text), `--opacity` is `0..1`
(default 0.3), and `--scale` is the image width as a page fraction.

#### `header-footer`

```
mpdfu header-footer <INPUT>... [--header <TEXT>] [--footer <TEXT>]
      [--pages <RANGE>] [--align left|center|right] [--font <NAME>]
      [--size <N>] [--color R,G,B] [--margin-top <N>] [--margin-bottom <N>]
      [--margin-left <N>] [--margin-right <N>] [--flatten] [--out <PATH>]
```

Draws a header line near the top and/or a footer line near the bottom of the
selected pages. Margins are in points (default 36). Placeholders expand per
page with the document's page count, the input file name, the document
title, and the current UTC date (the fixed `2000-01-01` date in
`--deterministic` mode). Pages outside `--pages` are untouched.

#### `page-numbers`

```
mpdfu page-numbers <INPUT>... [--format <TEXT>] [--start <N>]
      [--position <PRESET>] [--pages <RANGE>] [--font <NAME>] [--size <N>]
      [--color R,G,B] [--flatten] [--out <PATH>]
```

Adds automatic page numbers independent of headers/footers.
`--format` is a template with `{page}` and `{pages}` (default
`Page {page} of {pages}`), `--start` is the number shown on page 1
(default 1), and `--position` is a placement preset (default
`bottom-center`).

#### `insert`

```
mpdfu insert pages <INPUT>... --source <PDF> [--source-pages <RANGE>]
      [--position start|end|after:<N>] [--out <PATH>]
mpdfu insert image <INPUT>... --image <FILE> [--pages <RANGE>]
      [--rect X,Y,W,H | --position <PRESET>] [--width <N>] [--height <N>]
      [--opacity <0..1>] [--out <PATH>]
mpdfu insert link <INPUT>... --url <URL> (--region X,Y,W,H | --text <TEXT>)
      [--pages <RANGE>] [--border-width <N>] [--border-color R,G,B]
      [--highlight none|invert|outline|push] [--flatten] [--out <PATH>]
mpdfu insert help [SUBCOMMAND]
```

- `pages` imports pages of another PDF at the start, the end (default), or
  after page N; `--source-pages` limits the imported range. Outlines and
  form fields are retargeted by the engine and any loss is reported.
- `image` places a PNG/JPEG on selected pages: an explicit rectangle, or a
  preset with an optional width/height (aspect ratio kept when only one is
  given).
- `link` adds an `http`/`https` URI annotation over a region or over the
  first occurrence of existing page text. The clickable link stays
  clickable unless `--flatten` is given; flattening bakes the border and
  removes the annotation.

#### `flatten`

```
mpdfu flatten <INPUT>... [--forms on|off] [--annotations on|off]
      [--links on|off] [--out <PATH>]
```

Bakes dynamic content into static page content: form-field widgets,
annotations with appearances, and link annotations (their border is drawn
and the clickable annotation is removed, so flattened links leave zero
dynamic objects). Each class defaults to `on`; use `--links off` to keep
links clickable while flattening forms, for example. Inputs are never
modified.


## Global flags

| Flag | Meaning |
| --- | --- |
| `--out-dir <DIR>` | Write outputs into `<DIR>` instead of beside the input (runtime naming policy). |
| `--overwrite` | Allow replacing an existing output file. Without it, an existing target is refused with exit `6` and left unchanged. |
| `--dry-run` | Plan and report outputs without writing any files. |
| `--yes` | Suppress confirmation prompts only. It never enables overwriting and never permits silent input mutation. |
| `--json` | Emit exactly one structured result object on stdout; logs, progress, and prompts go to stderr. |
| `--quiet` | Suppress progress and warning messages on stderr (results are still printed). Conflicts with `--verbose`. |
| `--verbose` | Print extra diagnostics on stderr. Conflicts with `--quiet`. |
| `--deterministic` | Normalise timestamps and other varying metadata (handlers receive the fixed `D:20000101000000Z` timestamp via the operation context). |
| `--password <PASSWORD>` | Document password (highest precedence). |
| `--password-stdin` | Read the document password from the first line of stdin. |
| `-h`, `--help` | Root help before the command, per-command help after it; `mpdfu help [COMMAND]` also works. |
| `-V`, `--version` | `mpdfu 0.1.0` plus commit/feature build information, before the command. |

## JSON output

With `--json`, stdout contains **exactly one** JSON object — the
envelope — and nothing else, on success and on failure. Logs,
progress, warnings (also present in the envelope), and password
prompts go to stderr. The envelope schema is committed as
[`schemas/envelope.json`](schemas/envelope.json):

```json
{
  "schema_version": 1,
  "ok": true,
  "command": "inspect",
  "exit_code": 0,
  "inputs": ["report.pdf"],
  "outputs": [],
  "warnings": [],
  "errors": [],
  "result": { }
}
```

Fields:

- `schema_version` — envelope schema version (currently `1`).
- `ok` — `true` exactly when the exit code is `0`.
- `command` — the verb that ran, or `null` when parsing failed first.
- `exit_code` — the process exit code (`0`–`9`, see below).
- `inputs` / `outputs` — paths the handler used (outputs are the
  planned paths in `--dry-run` mode).
- `warnings` — non-fatal warning strings.
- `errors` — structured error objects (empty on success):
  `category` (stable machine name), `exit_code`, `message` (the same
  plain-language text human mode prints), `file` (related path or
  `null`), `cause` (underlying cause or `null`), and `next_step`
  (suggested action or `null`).
- `result` — the verb's structured result object, or `null` on
  failure. For `inspect` it is the document-info object described by
  [`schemas/inspect-result.json`](schemas/inspect-result.json). For the
  Insert verbs (`watermark`, `header-footer`, `page-numbers`, `insert`,
  `flatten`) it is described by
  [`schemas/insert-result.json`](schemas/insert-result.json); for the
  security verbs (`encrypt`, `decrypt`, `permissions`) by
  [`schemas/security-result.json`](schemas/security-result.json), and for
  the signing verbs (`sign`, `clear`) by
  [`schemas/signing-result.json`](schemas/signing-result.json), for
  `compress` by [`schemas/compress-result.json`](schemas/compress-result.json),
  for `redact` by [`schemas/redact-result.json`](schemas/redact-result.json),
  and for `ocr`/`langpack` by
  [`schemas/ocr-result.json`](schemas/ocr-result.json) /
  [`schemas/langpack-result.json`](schemas/langpack-result.json), for
  `image2pdf` by
  [`schemas/image2pdf-result.json`](schemas/image2pdf-result.json), and for
  `scan` by [`schemas/scan-result.json`](schemas/scan-result.json).

Human-readable output is the default. The process exit code always
matches the envelope `exit_code`. A handler that finishes its work but reports
item-level failure or cancellation (currently only `batch`) returns a normal
outcome whose `data` carries `exit_code`, `error_category`, and `error_message`;
the frontend renders one envelope with `ok: false` and that code, keeping the
structured result available instead of discarding it into a bare error.

For `batch`, `result` is described by
[`schemas/batch-result.json`](schemas/batch-result.json).

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | success |
| `1` | completed verification with a negative result |
| `2` | usage (bad arguments, unknown command, or a registered verb that is not implemented yet in this build) |
| `3` | missing or unreadable input |
| `4` | password required or incorrect |
| `5` | unsupported or corrupt input |
| `6` | output collision (existing target, no `--overwrite`) |
| `7` | batch completed with item failures |
| `8` | cancelled |
| `9` | internal error |

Every code is produced through one central mapping from the runtime
error taxonomy (`MpdfuError` category → exit code) and is covered by
table-driven tests. Code `1` is produced by `verify` when the check ran
to completion and reported a negative result: at least one signature is
invalid, untrusted, expired, revoked locally, or was modified after
signing. `verify` exits `0` only when every signature is valid and
trusted; input, password, and corrupt-file failures keep codes
`3`/`4`/`5`.

Not-implemented verbs exit `2` (usage) in both text and JSON modes —
a registered stub is a usage-level answer, not an internal error —
with the message `command '<verb>' is not implemented yet in this build`.

## Passwords

Sources are consulted in this precedence order, and the first one
that supplies a value wins (later sources are not consulted, so a
wrong `--password` does not fall back to the environment):

1. `--password <PASSWORD>` flag (use the `--password=<PASSWORD>` form
   when the password itself starts with `-`).
2. `MPDFU_PASSWORD` environment variable (an empty value is ignored).
3. `--password-stdin`: the first line of stdin.
4. Interactive prompt — only when stdin is a terminal, only after a
   handler reports that a password is required, and only once.

Prompts are never shown when stdin is not a terminal, so piped or
closed stdin never hangs. Passwords are never echoed by the CLI,
never logged, and never included in JSON output or error messages;
they live in a redacted, zeroizing secret type in memory for the
duration of the run. `--yes` does not suppress the password prompt:
it suppresses confirmations, not credential input.

## Output safety

- Without `--overwrite`, an existing output target is refused with
  exit `6` and the existing file is unchanged, including in
  `--dry-run` plans, which report the collision too.
- `--dry-run` writes nothing; handlers report planned outputs in the
  outcome (and in JSON `outputs`) instead.
- `--yes` only suppresses confirmation prompts. It never enables
  overwriting by itself, and handlers must refuse an output path that
  names an input file even with `--overwrite --yes` (the operation
  context provides this check).
- Output names follow the runtime naming policy
  (`<stem>-<operation><extension>`, optionally relocated with
  `--out-dir`), and writes go through the runtime atomic-write API,
  so a failed run leaves no partial output.

## Examples

```sh
mpdfu --help
mpdfu inspect report.pdf
mpdfu --json inspect report.pdf
mpdfu inspect protected.pdf --password-stdin < pw.txt
mpdfu merge cover.pdf report.pdf --pages 1-3 --out quarterly
mpdfu split report.pdf --bookmark-level 1 --bookmark-regex '^Chapter'
mpdfu extract report.pdf --pages 1-3,7,9-11 --separate
mpdfu rotate scan.pdf --angle 90 --mode delta
mpdfu mix front.pdf back.pdf --reverse
mpdfu form inspect application.pdf
mpdfu form fill application.pdf --set 'person.name=Ada Lovelace' --set agree=Yes
mpdfu form export application.pdf --format json --data-out fields.json
mpdfu form import application.pdf --data fields.json --on-mismatch skip
mpdfu form flatten application.pdf --annotations
mpdfu watermark report.pdf --text DRAFT --opacity 0.2 --rotation 45
mpdfu header-footer report.pdf --footer '{filename} - page {page} of {pages}'
mpdfu page-numbers report.pdf --format '{page}/{pages}' --start 1
mpdfu insert pages report.pdf --source appendix.pdf --position after:2
mpdfu insert image report.pdf --image logo.png --pages 1 --width 120
mpdfu insert link report.pdf --url https://example.com --text 'Read more'
mpdfu flatten report.pdf --forms on --links on
mpdfu compress report.pdf --profile ebook
mpdfu compress report.pdf --profile custom --dpi 200 --quality 70
mpdfu redact contract.pdf --rect 1,72,600,300,120 --yes
mpdfu encrypt report.pdf --owner-password 'owner secret' --deny-copy --deny-modify
mpdfu encrypt report.pdf --user-password open --owner-password owner
mpdfu permissions protected.pdf --password open
mpdfu permissions protected.pdf --password owner --allow-copy --out relaxed.pdf
mpdfu decrypt protected.pdf --password open
mpdfu sign report.pdf --keystore keys --keystore-passphrase 'store pass' \
      --cert-label 'Ada Lovelace' --visible --reason Approved
mpdfu verify report-signed.pdf --trust trust.pem --json
mpdfu clear report-signed.pdf --all --yes
mpdfu batch --operation rotate --input a.pdf --input b.pdf \
       --arg --angle --arg 90 --arg '{input}' --out-dir rotated --report batch.json
mpdfu batch --operation encrypt --input-list files.txt \
       --arg --user-password open --arg '{input}' --json
mpdfu ocr scan.pdf --pages 1-3 --lang eng --orientation auto
mpdfu --json ocr scan.pdf --helper /local/bin/tesseract --tessdata /local/tessdata
mpdfu langpack list
mpdfu langpack install --dir ./language-packs --lang fra
mpdfu langpack remove fra
mpdfu --json merge a.pdf b.pdf
```

## Recipe for feature workers

Domain crates never depend on this crate. The handler contract lives
in `mpdfu-runtime` (`src/command.rs`), so a domain implements its
verbs entirely inside its own crate:

1. In your domain's `src/lib.rs`, add the verb to `COMMANDS` with a
   one-line `about`. Keep `SCREENS` as-is unless the GUI worker owns a
   screen change.
2. In your domain's `src/cli.rs` (create it if needed, and
   `pub mod cli;` plus re-export `HANDLERS` from `lib.rs`), add a
   `VerbHandler { verb, usage, handler }` entry per verb and implement
   the handler functions. The CLI frontend aggregates one handler
   table per domain (`HANDLER_TABLES` in `mpdfu-cli/src/lib.rs`), so
   adding a verb to an existing domain requires **no** frontend edit
   and no edit to any other domain.
3. Parse `invocation.args` yourself. Global flags listed above are
   already removed by the parser and are reserved names; everything
   else (positionals, your own flags) reaches you verbatim, including
   a `--` terminator token when present (tokens after it are
   positionals). Add a
   third-party argument parser to your own crate's `Cargo.toml` if
   you want one.
4. Use `invocation.context` (an `OperationContext`) for the shared
   behaviour: `password_text()`, `plan_output(input, &Operation)` for
   deterministic naming and collision policy, `ensure_output_writable`
   / `ensure_output_not_input` for explicit paths,
   `write_output(path, bytes)` for atomic dry-run-aware writes, and
   `deterministic_timestamp()` in deterministic mode.
5. Return a `CommandOutcome` on success: `inputs`, `outputs`,
   `warnings`, a one-line `summary`, the human `detail` report, and
   structured `data` (a JSON object) for `--json`. Never print to
   stdout yourself — the frontend renders text detail or the JSON
   envelope from the outcome, keeping stdout clean.
6. Return `MpdfuError` values for failures so the exit code follows
   the table above (`usage` → 2, `input_unavailable` → 3,
   `password_*` → 4, `unsupported` → 5, `output_collision` → 6,
   `batch_partial_failure` → 7, `cancelled` → 8, `internal` → 9,
   `verification_negative` → 1). Until a verb is implemented, return
   `mpdfu_runtime::command::not_implemented_usage(verb)` (exit `2`).
7. Add tests in your domain crate for parsing, behaviour, and errors.
8. Update the shared contract files in this crate — the only
   cross-crate edits a new verb needs: set `implemented` for the verb
   in `cli-grammar.json`, add specific usage/arguments text if the
   placeholder changes, add the verb to `IMPLEMENTED_VERBS` in
   `src/lib.rs` when it stops being a stub, and add a JSON Schema
   under `schemas/` if the verb has a new `result` shape. The grammar
   and schema tests will fail until these match the code.

Example stub (pages domain, `crates/mpdfu-pages/src/cli.rs`) and the
implemented `inspect` handler next to it in the same file show the
shape end to end.
