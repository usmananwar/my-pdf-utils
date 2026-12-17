# Batch processing

`batch` applies one non-interactive operation to a queue of documents. It is
available from the `mpdfu` CLI and from the Batch screen of the desktop GUI.
Everything stays on the local machine: there is no network access, no
telemetry, and no upload of reports or documents.

## Architecture choice

The batch domain (`mpdfu-batch`) depends only on `mpdfu-engine` and
`mpdfu-runtime`. It deliberately does **not** link any feature domain or
frontend. Instead, the runner launches the local `mpdfu` executable as a
child process with an **explicit argv** — never a shell, never a command
string built from user content — and reads the child's `--json` envelope and
exit code to classify each item. A new non-interactive verb becomes batchable
as soon as its CLI handler lands; no batch-core or cross-domain edit is
needed. The CLI and GUI therefore share one execution path and one report
format.

The executable is resolved in this order: an explicit path (`--cli-bin` or
the GUI field), the `MPDFU_CLI_BIN` environment variable, the running binary
when it is `mpdfu`, then a sibling `mpdfu`/`mpdfu.exe` next to the GUI
executable. If none exists, the run fails with a clear usage message and the
remedy. Only a local file is ever executed; no downloader or updater is
involved.

## CLI usage

```
mpdfu batch --operation <VERB> --input <PATH>... [--arg <TOKEN>]...
       [--input-list <FILE>] [--input-add <PATH>] [--stop-on-error]
       [--report <PATH>] [--report-format json|text]
       [--cli-bin <PATH>] [--cancel-file <PATH>] [--json]
```

- `--operation` / `--verb`: the verb to apply to every item.
- `--input <PATH>`: start a new item with one input; repeat for more items.
- `--input-add <PATH>`: append another input to the current item. Use this
  with the multi-input verbs `merge` and `mix`.
- `--input-list <FILE>`: one input path per line; blank lines and lines
  starting with `#` are ignored. Each line becomes its own item.
- `--arg <TOKEN>`: append one verb-specific token to the per-item template,
  in order. `--arg=<TOKEN>` is also accepted.
- `--stop-on-error`: stop after the first failed item. The default continues
  with the remaining items.
- `--report <PATH>`: write a local report atomically; `--report-format`
  selects `json` (default) or a human-readable `text` summary.
- `--cli-bin <PATH>`: explicit executable path (also `MPDFU_CLI_BIN`).
- `--cancel-file <PATH>`: request cooperative cancellation while this file
  exists. The engine checks it about every 100 ms, including during a child
  process.

The global flags keep their documented meaning: `--out-dir`, `--overwrite`,
`--dry-run`, `--yes`, `--json`, `--quiet`, `--verbose`, `--deterministic`,
and the password sources. Passwords reach children through the environment,
not argv, and are redacted from all reports and error text.

Examples:

```sh
# Ten rotations, deterministic names, local report
mpdfu batch --operation rotate --input-list scans.txt \
       --arg --angle --arg 90 --arg '{input}' --out-dir rotated \
       --report reports/rotate.json --json --deterministic

# Encrypt several documents (the new passwords are verb-specific args)
mpdfu batch --operation encrypt --input-list files.txt \
       --arg --user-password open --arg '{input}' --json
```

### Argument template grammar

The template is a **list of tokens**, not a command line. Each token becomes
one argv element; nothing is split on whitespace and no shell is involved, so
file names containing spaces, quotes, semicolons, or leading dashes stay
plain data. A `--` terminator is inserted immediately before expanded inputs
so a malicious name beginning with `-` remains positional.

- A token that is exactly `{input}` expands to one argv element per input in
  the item. It **must be the last template token**, because everything after
  `--` is positional in the child parser.
- `{stem}`, `{filename}`, `{dir}`, and `{index}` expand to the first input's
  stem, file name, parent directory, and one-based item index.
- `{{` and `}}` yield literal braces.
- Every other token is forwarded byte-for-byte. This includes a child verb's
  own placeholders, so `--footer '{filename} - page {page}'` keeps working.
- Tokens that are exactly `--out` or `--data-out` (including `--out=…`) are
  refused: an explicit output path would bypass the staging area and break
  the atomic/cancellation guarantees.

Validation runs before any child starts: an unknown verb, an empty job, a
wrong number of inputs for the verb, an unknown standalone placeholder, an
empty/NUL-containing token, or a misplaced `{input}` produce a usage error
(exit `2`) with an actionable message. Missing input *files* are not a spec
error; they become ordinary per-item failures so the rest of the queue still
runs.

## GUI usage

Open **Batch** from the tool navigation. The panel provides:

- an input queue with path fields, add/empty-row, up/down, and remove
  controls; files can also be **dragged and dropped onto the panel** (a small
  shell hook routes drops there instead of opening tabs while Batch is
  active);
- an operation selector offering the implemented verbs, plus the same
  argument-token list and output/report options as the CLI;
- Start and Cancel buttons, a determinate progress bar with an AccessKit
  name, live per-item statuses, a final summary, output paths, local report
  path, and actionable error text.

All visible strings come from the `TextId`/`en.json` bundle. Start runs on the
shared background `JobManager`; rendering only polls events, so the UI thread
never blocks on document work. Cancellation flips an atomic flag immediately
and the worker acknowledges within a second by killing its child and removing
partial work. The form and the CLI parser build the same `BatchJobSpec`, and a
headless test asserts their equivalence.

The file picker in the shell still opens files as tabs; the Batch panel
accepts typed paths and drag-and-drop. This keeps the shell hook minimal.

## Statuses and exit codes

Item statuses: `pending`, `running`, `ok`, `failed`, `cancelled`, and
`unsupported` (a registered verb that is not implemented in this build).

| Exit code | Meaning |
| --- | --- |
| `0` | every item succeeded |
| `7` | the batch finished, but at least one item failed or was unsupported |
| `8` | cancellation was requested and acknowledged |
| `2` | invalid job specification or missing local executable |
| `9` | fatal setup or internal error |

Progress and per-item lines are written to stderr at least once per second;
with `--json` stdout still contains exactly one envelope. The envelope keeps
the full report under `result.report`
([schema](../crates/mpdfu-cli/schemas/batch-result.json)), with `ok: false`
and a structured `errors` entry for exit `7`/`8`.

## Report format

The local report is a JSON object (or a text summary) written with the
runtime atomic writer. It contains the schema version, non-secret settings,
one record per item (one-based index, inputs, committed or planned outputs,
final status, duration in milliseconds, redacted error text, and child exit
code), summary counts, the cancellation flag, warnings, and total duration.
Argument **values** and document content are never recorded, and known
password values are replaced with `[redacted]` in any error text before it is
stored or printed. Reports are local files only and are never uploaded.

## Deterministic naming, collisions, and fault safety

Each child writes into a fresh per-item staging directory. After success, the
engine reads the staged files and commits them to the final output directory
as `<index padded>_<child-output-name>` (for example
`001_report-rotate.pdf`). The index makes outputs from identical stems in
different directories unique; the same inputs and settings always produce the
same names. Without `--out-dir`, every output goes beside the first queued
input, even when later inputs are in other directories. If a target already
exists, the item fails with an output collision (exit `6` in the child,
recorded as a failed item, batch exit `7`) and the existing file is left
untouched; `--overwrite` permits replacement.

A failed or cancelled item commits none of its staged files and its staging
directory is removed. Inputs are never written. Tests inject faults on a
third of the items (including a target path turned into a directory) and
assert that zero partial or corrupt output files remain.

## Cancellation

- CLI: create the file named by `--cancel-file` (the test harness does this
  from another thread); the engine notices it within ~100 ms.
- GUI: press **Cancel**. The `JobManager` flag flips immediately and the
  observer forwards it to the runner at every progress tick.

The runner polls the child with `try_wait` every 50 ms; on cancellation it
kills and reaps the child, acknowledges immediately, removes that item's
staging directory, keeps already-committed outputs, and marks unrun items
`cancelled`, retaining each item's declared input paths in the report. The
process exits with code `8`. Completed items are never rolled back.

## Limitations

- One job applies one operation. A mixed workload is two jobs; the test suite
  runs twenty items across two operations to cover both.
- Multi-input verbs (`merge`, `mix`) are supported through `--input-add`, but
  their output naming follows the child verb and only the first input's stem
  is used for the deterministic prefix.
- Registered-but-unimplemented verbs produce per-item `unsupported` outcomes
  rather than being rejected up front; they come online automatically as the
  handlers land.
- Explicit output paths are disallowed in templates; use the default naming
  and `--out-dir`.
- The GUI's in-app picker routes selections to document tabs; queue input is
  by typed path or drag-and-drop.
