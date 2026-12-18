# CLI reference

`mpdfu` is the offline command-line frontend of my-pdf-utils. This page is the
verb index; the complete flag-by-flag contract (argument grammar, JSON schemas,
output-safety rules, password handling) is in
[`crates/mpdfu-cli/README.md`](../crates/mpdfu-cli/README.md).

```text
mpdfu [GLOBALS] <COMMAND> [ARGS]...
mpdfu --help
mpdfu <COMMAND> --help
mpdfu --version
```

Global flags may appear before or after the command. Use `--` to pass a
following token verbatim as a positional argument.

## Global flags

| Flag | Meaning |
| --- | --- |
| `--out-dir <DIR>` | Write outputs into `DIR` instead of beside the input |
| `--overwrite` | Allow replacing an existing output file |
| `--dry-run` | Plan and report outputs without writing files |
| `--yes` | Suppress confirmation prompts (never enables overwriting) |
| `--json` | Emit exactly one structured JSON result object on stdout |
| `--quiet` / `--verbose` | Less / more diagnostics on stderr (mutually exclusive) |
| `--deterministic` | Normalise timestamps and varying metadata |
| `--password <PASSWORD>` | Document password (highest precedence) |
| `--password-stdin` | Read the document password from the first line of stdin |
| `-h`, `--help` | Root help, or per-command help after a command |
| `-V`, `--version` | Version and build information |

Password precedence: `--password`, then the `MPDFU_PASSWORD` environment
variable, then `--password-stdin`, then an interactive prompt when stdin is a
terminal. Passwords are never echoed, logged or included in JSON output.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Verification completed with a negative result (`verify`) |
| `2` | Usage error, unknown command, or a registered verb not implemented in this build |
| `3` | Missing or unreadable input |
| `4` | Password required or incorrect |
| `5` | Unsupported or corrupt input |
| `6` | Output collision (existing target without `--overwrite`) |
| `7` | Batch finished with item failures |
| `8` | Cancelled |
| `9` | Internal error |

## JSON output

With `--json`, stdout contains exactly one envelope and nothing else:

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

The process exit code always matches `exit_code`. Error objects carry
`category`, `exit_code`, `message`, `file`, `cause` and `next_step`. Committed
schemas live in `crates/mpdfu-cli/schemas/` (`envelope.json`, `inspect-result.json`,
`batch-result.json`, `compress-result.json`, `form-result.json`,
`image2pdf-result.json`, `insert-result.json`, `langpack-result.json`,
`ocr-result.json`, `redact-result.json`, `scan-result.json`,
`security-result.json`, `signing-result.json`).

## Verbs (26)

All 26 registered verbs are implemented. Conversion targets and their measured
fidelity are described in [convert.md](convert.md); the same limits apply to
the CLI and GUI.

### Page tools

| Verb | Usage | Guide |
| --- | --- | --- |
| `inspect` | `mpdfu inspect <INPUT>` | [cli contract](../crates/mpdfu-cli/README.md) |
| `merge` | `mpdfu merge <INPUT>... [--pages <RANGE>]... [--blank-pages N] [--outlines keep\|drop\|prefix] [--form-collisions rename\|drop\|fail]` | [cli contract](../crates/mpdfu-cli/README.md) |
| `split` | `mpdfu split <INPUT> (--at <PAGES> \| --every N \| --target-size SIZE \| --bookmark-level N)` | [cli contract](../crates/mpdfu-cli/README.md) |
| `extract` | `mpdfu extract <INPUT> --pages <RANGE> [--separate]` | [cli contract](../crates/mpdfu-cli/README.md) |
| `rotate` | `mpdfu rotate <INPUT>... --angle <DEG> [--pages <RANGE>]... [--mode absolute\|delta]` | [cli contract](../crates/mpdfu-cli/README.md) |
| `mix` | `mpdfu mix <INPUT> <INPUT>... [--pages <RANGE>]... [--reverse]` | [cli contract](../crates/mpdfu-cli/README.md) |

```sh
mpdfu inspect report.pdf
mpdfu --json inspect protected.pdf --password-stdin < pw.txt
mpdfu merge cover.pdf report.pdf --pages 1-3 --out quarterly
mpdfu split report.pdf --bookmark-level 1 --bookmark-regex '^Chapter'
mpdfu extract report.pdf --pages 1-3,7,9-11 --separate
mpdfu rotate scan.pdf --angle 90 --mode delta
mpdfu mix front.pdf back.pdf --reverse
```

Page ranges are 1-based and shared by the page verbs: `1-3,5,8-10,last`,
`all`, `4-` (open ended), `4-last`.

### Create / conversion

| Verb | Usage | Guide |
| --- | --- | --- |
| `image2pdf` | `mpdfu image2pdf <INPUT>... [--page-size SIZE] [--orientation portrait\|landscape] [--fit fit\|actual\|crop] [--ocr]` | [create.md](create.md) |
| `scan` | `mpdfu scan [--backend sane\|wia\|imagecapture] [--device ID] [--dpi N] [--list-devices] [--ocr]` | [create.md](create.md) |
| `convert` | `mpdfu convert <docx\|xlsx\|pptx\|html\|rtf\|txt\|png\|jpg\|tiff\|pdfa> <INPUT> [--out PATH] [--pages RANGES] [--ocr] [--pdfa-profile 2b\|1b\|3b]` | [convert.md](convert.md) |

```sh
mpdfu image2pdf front.png back.jpg --page-size a4 --fit fit
mpdfu image2pdf scan.tiff --orientation landscape --order input --json
mpdfu image2pdf page.png --ocr --ocr-lang eng
mpdfu scan --backend sane --list-devices
```

### OCR

| Verb | Usage | Guide |
| --- | --- | --- |
| `ocr` | `mpdfu ocr <INPUT> [--pages <RANGE>] [--lang <CODE>]... [--dpi N] [--orientation auto\|on\|off] [--helper PATH] [--tessdata DIR] [--out PATH]` | [ocr.md](ocr.md) |
| `langpack` | `mpdfu langpack <install\|list\|remove\|help> [...]` | [ocr.md](ocr.md) |

```sh
mpdfu ocr scan.pdf --pages 1-3 --lang eng --orientation auto
mpdfu --json ocr scan.pdf --helper /local/bin/tesseract --tessdata /local/tessdata
mpdfu langpack install --dir ./language-packs --lang fra
mpdfu langpack list
```

Packaged builds point at the bundled helper and English data automatically.
Only English is bundled; an explicit `--lang` replaces the default `eng`.

### Editing

| Verb | Usage | Guide |
| --- | --- | --- |
| `compress` | `mpdfu compress <INPUT> [--profile screen\|ebook\|printer\|custom] [--dpi N] [--quality N]` | [compress.md](compress.md) |
| `redact` | `mpdfu redact <INPUT> (--rect PAGE,X,Y,W,H \| --page N --rect X,Y,W,H)... --yes` | [redact.md](redact.md) |
| `watermark` | `mpdfu watermark <INPUT>... (--text TEXT \| --image FILE) [--pages RANGE] [--position PRESET] [--opacity 0..1]` | [insert.md](insert.md) |
| `header-footer` | `mpdfu header-footer <INPUT>... [--header TEXT] [--footer TEXT] [--pages RANGE] [--align left\|center\|right]` | [insert.md](insert.md) |
| `page-numbers` | `mpdfu page-numbers <INPUT>... [--format TEXT] [--start N] [--position PRESET]` | [insert.md](insert.md) |
| `insert` | `mpdfu insert <pages\|image\|link\|help> ...` | [insert.md](insert.md) |
| `flatten` | `mpdfu flatten <INPUT>... [--forms on\|off] [--annotations on\|off] [--links on\|off]` | [insert.md](insert.md) |

```sh
mpdfu compress report.pdf --profile ebook
mpdfu redact contract.pdf --rect 1,72,600,300,120 --yes
mpdfu watermark report.pdf --text DRAFT --opacity 0.2
mpdfu header-footer report.pdf --footer '{filename} - page {page} of {pages}'
mpdfu page-numbers report.pdf --format '{page}/{pages}' --start 1
mpdfu insert pages report.pdf --source appendix.pdf --position after:2
mpdfu flatten report.pdf --forms on --links on
```

Redaction is destructive and requires `--yes` (or a confirmed GUI action);
`--dry-run` needs no confirmation.

### Forms

| Verb | Usage | Guide |
| --- | --- | --- |
| `form` | `mpdfu form <inspect\|fill\|export\|import\|reset\|flatten\|create\|edit\|delete\|tab-order> ...` | [forms.md](forms.md) |

```sh
mpdfu form inspect application.pdf
mpdfu form fill application.pdf --set 'person.name=Ada Lovelace' --set agree=Yes
mpdfu form export application.pdf --format json --data-out fields.json
mpdfu form import application.pdf --data fields.json --on-mismatch skip
mpdfu form flatten application.pdf --annotations
```

### Security

| Verb | Usage | Guide |
| --- | --- | --- |
| `encrypt` | `mpdfu encrypt <INPUT> [--user-password PW] [--owner-password PW] [--allow-PERM \| --deny-PERM]...` | [encryption.md](encryption.md) |
| `decrypt` | `mpdfu decrypt <INPUT>` | [encryption.md](encryption.md) |
| `permissions` | `mpdfu permissions <INPUT> [--allow-PERM \| --deny-PERM]...` | [encryption.md](encryption.md) |
| `sign` | `mpdfu sign <INPUT> (--pkcs12 FILE \| --cert PEM --key PEM \| --keystore DIR --keystore-passphrase PW ...) [--visible \| --invisible]` | [signing.md](signing.md) |
| `verify` | `mpdfu verify <INPUT> [--trust <PEM>]... [--revocation <JSON>]` | [signing.md](signing.md) |
| `clear` | `mpdfu clear <INPUT> (--all \| --signature <INDEX\|NAME>)... --yes` | [signing.md](signing.md) |

```sh
mpdfu encrypt report.pdf --owner-password 'owner secret' --deny-copy --deny-modify
mpdfu permissions protected.pdf --password owner --allow-copy --out relaxed.pdf
mpdfu decrypt protected.pdf --password open
mpdfu sign report.pdf --keystore keys --keystore-passphrase 'store pass' \
      --cert-label 'Ada Lovelace' --visible --reason Approved
mpdfu verify report-signed.pdf --trust trust.pem --json
mpdfu clear report-signed.pdf --all --yes
```

Permission names: `print`, `modify`, `copy`, `annotate`, `fill-forms`,
`assemble`, `high-quality-print` (`extract` aliases `copy`). New protection is
AES-256. `verify` exits `0` only for valid, trusted signatures; a completed
negative result exits `1`.

### Batch

| Verb | Usage | Guide |
| --- | --- | --- |
| `batch` | `mpdfu batch --operation <VERB> --input <PATH>... [--arg TOKEN]... [--report PATH] [--stop-on-error]` | [batch.md](batch.md) |

```sh
mpdfu batch --operation rotate --input a.pdf --input b.pdf \
     --arg --angle --arg 90 --arg '{input}' --out-dir rotated --report batch.json
mpdfu batch --operation encrypt --input-list files.txt \
     --arg --user-password --arg open --arg '{input}' --json
```

Exit `7` means the batch completed with item failures; the per-item report is
still produced.

## Related binaries

- `my-pdf-utils` - the GUI (`--version`, `--help`, `--smoke-exit` for headless checks).
- `mpdfu-printer` - headless print helper used by the virtual printer; it is
  not one of the 26 CLI verbs. See [printing-scanning.md](printing-scanning.md)
  and `tools/print/README.md`.
