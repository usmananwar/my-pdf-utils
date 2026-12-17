# Forms guide

The forms domain works on standard interactive `AcroForm` fields: it
inspects them, fills values, creates and edits fields, rewrites the tab
order, resets defaults, flattens the form into page content, and exchanges
field data as FDF, XFDF, JSON, or CSV. Everything runs locally on files
you choose; nothing is uploaded and no network access is ever used.

The same operations are available from three places:

- the CLI verb family `mpdfu form ...` (this document's examples),
- the GUI **Forms** screen (`my-pdf-utils`), and
- the `mpdfu-forms` library API, which both frontends call.

## Field types

| Type | PDF basis | Value behaviour |
| --- | --- | --- |
| Text | `/FT /Tx` | Free text; single or multiline. |
| Checkbox | `/FT /Btn` | On/off state name (for example `Yes` or `Off`). |
| Radio group | `/FT /Btn` + radio flag | One export value for the whole group. |
| Combo box | `/FT /Ch` + combo flag | One option (or free text when editable). |
| List box | `/FT /Ch` | One option, or several when multi-select. |
| Push button | `/FT /Btn` + push flag | Carries a declared action (URI or go-to page), **never a value**. |
| Signature | `/FT /Sig` | Preserved for the signing workflow; signing is not part of this build. |

Value-bearing fields are filled and persisted together with their
appearance streams, so a viewer shows the new value without needing
`/NeedAppearances`. Push buttons are created and configured with their
action and caption; filling one is a usage error. Signature fields are
reported as requiring the signing workflow instead of being filled with
text.

## CLI quick start

```sh
# Inspect fields, properties, tab order, and XFA status.
mpdfu form inspect application.pdf

# Fill values (repeat --set for one multi-select field).
mpdfu form fill application.pdf \
  --set 'person.name=Ada Lovelace' \
  --set agree=Yes \
  --set 'tags=alpha' --set 'tags=gamma'

# Fill and flatten in one run (destructive).
mpdfu form fill application.pdf --set agree=Yes --flatten --annotations

# Exchange data.
mpdfu form export application.pdf --format json --data-out fields.json
mpdfu form import application.pdf --data fields.json --on-mismatch skip
mpdfu form export application.pdf --format xfdf

# Reset all fields, or one field, to their defaults.
mpdfu form reset application.pdf
mpdfu form reset application.pdf --field person.name

# Flatten the interactive form into static page content.
mpdfu form flatten application.pdf --annotations

# Author fields.
mpdfu form create application.pdf --name contact.email --type text \
  --page 2 --rect 100,600,200,24 --tooltip 'E-mail' --required
mpdfu form edit application.pdf --field contact.email --rect 120,620,220,24
mpdfu form delete application.pdf --field contact.email
mpdfu form tab-order application.pdf --order 'person.name,person.age,agree'
```

Run `mpdfu form help` for the subcommand list and
`mpdfu form help <SUBCOMMAND>` for one subcommand.

`--rect` is `X,Y,WIDTH,HEIGHT` in points (origin bottom-left, as stored in
the PDF); `--color` is `R,G,B` in `0.0..=1.0`; `--action` is
`uri:<text>` or `page:<n>`.

### Output naming

| Operation | Default output |
| --- | --- |
| fill, import, reset, create, edit, delete, tab-order | `<stem>-form.pdf` |
| flatten | `<stem>-flatten.pdf` (runtime naming policy) |
| export | `<stem>-form.<fdf|xfdf|json|csv>` |

`--out-dir` relocates any of them and `--out`/`--data-out` overrides the
name. An existing target is refused (exit `6`) unless `--overwrite` is
given. `--dry-run` plans and reports the output without writing anything.
The input file is never modified: an explicit output naming the input is
refused even with `--overwrite --yes`.

## Tab order

`mpdfu form inspect` reports two sequences:

- the **document order** (field-tree order, also the logical order the GUI
  Tab/Shift+Tab traversal follows), and
- the **per-page widget order** (`/Annots` order on each page).

`mpdfu form tab-order --order NAME,...` rewrites the field tree, each
page's annotation order, and sets `/Tabs /S` on pages carrying widgets, so
conforming viewers and the GUI agree. With `--page <N>` only that page's
widget order is rewritten. The order must list every field (of the page)
exactly once.

## Data exchange mapping

Field names are fully qualified dot-joined names, exactly as reported by
`inspect`. A scalar field has one value; a multi-select list has several.

- **FDF** – a form-data dictionary: `/Fields [ << /T (name) /V (value) >> ... ]`.
  Multi-value fields use an array `/V [(a) (b)]`. Text is PDF text-string
  encoded (ASCII literal, UTF-16 for other text).
- **XFDF** – XML `<xfdf><fields><field name="..."><value>...</value></field>...</fields></xfdf>`.
  Nested `<field name="person"><field name="name">` elements are joined
  with dots on import.
- **JSON** – `{"schema": "mpdfu-form-data", "version": 1, "fields":
  [{"name": "...", "values": ["..."]}, ...]}`. Field names are the header
  keys of every record.
- **CSV** – the header `name,value`, then one row per value (a repeated
  name row for multi-value fields). A row with only a name means "no
  values"; an empty second column means the empty string. Values are
  quoted per RFC 4180 when needed.

`export` writes every value-bearing field, including empty ones, so
`export` → `import` round-trips identically for all four formats.

`import` compares the data with the document and reports:

- fields present in the data but **absent from the document**,
- document fields **absent from the data** (left untouched),
- fields present but not fillable (push buttons, signature fields), and
- the number of applied fields.

With `--on-mismatch skip` (the default) the matching fields are applied and
the rest reported; with `--on-mismatch fail` the command exits `2` before
writing anything when the data names a field the document does not have
(document fields absent from the data are always just reported and left
untouched). Names must match exactly, so a value can never be
written into the wrong field. Malformed data files fail with exit `5` and a
message naming the format and the problem.

## XFA handling

Documents can carry XFA form data alongside `AcroForm` fields.

- **Inspection** always reports the XFA packets and preserves them.
- **Hybrid documents** (XFA plus `AcroForm` fields) can be filled and
  edited; the XFA packet is preserved untouched and the result warns that
  viewers preferring XFA may not show the `AcroForm` value.
- **XFA-only documents** (an XFA form without `AcroForm` fields) are
  preserved untouched; editing them is refused with an explicit
  limitation message.
- **Flattening** a document with XFA is refused: it would drop the XFA
  content silently.

No operation silently removes or corrupts XFA data.

## Limitations

- Push buttons store a declared action (`URI` or go-to page); this offline
  software never opens links or runs actions itself.
- Signature fields can be created, inspected, preserved, deleted, and
  flattened, but not signed or verified; that is the signing workflow's
  job and is not part of this build.
- Flattening paints each widget's appearance into the page content and
  removes the interactive form. A signed signature field loses its
  interactive signature when flattened (the visible appearance stays).
- Generated appearances use a standard Helvetica font resource; complex
  scripts outside its encoding may not render perfectly in every viewer,
  although the stored value stays exact.
- Editing field appearance covers font size, text colour, alignment, and
  multiline; it does not import custom fonts.
- Encrypted inputs are opened with the CLI password sources; saved copies
  are written unencrypted and the result warns about it (re-encryption
  belongs to the security domain).

## GUI Forms screen

The Forms screen mirrors the CLI: choose a document (with an optional
password), inspect fields, select one from the list, then fill, edit,
create, delete, reset, flatten, or exchange data. Long work runs as a
background job with progress and cancel. The tab-order list has move
up/down controls plus a logical Tab/Shift+Tab walk, and flattening requires
an explicit confirmation checkbox. Every string comes from the English
string bundle, and the field and tab lists expose accessible names.

## Offline and security behaviour

- No network, telemetry, account, or cloud access: all work happens on
  local files.
- Passwords are read through the CLI's documented sources (flag,
  environment, stdin, terminal prompt) and never logged or echoed.
- Outputs are written atomically through the runtime writer; a failed run
  leaves no partial file, and the input is never mutated.
- Data files are plain local files: treat exported form data (which can
  contain personal information) like the PDF itself.
