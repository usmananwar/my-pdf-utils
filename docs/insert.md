# Insert tools: watermarks, headers/footers, page numbers, content, and flattening

The Insert tools add content to PDF documents and can bake dynamic content
into static page content. Everything runs on your computer: the software never
connects to the network, and a web link it inserts is opened only when *you*
click it in a viewer, through your operating system's browser.

## Where to find it

- **Desktop app:** open the **Edit & Redact** screen and switch the workspace
  selector to **Insert tools**. The form covers every tool, supports batches,
  presets, recent settings, and a parameter preview, and runs in the
  background with progress and cancel.
- **Command line:** the verbs `watermark`, `header-footer`, `page-numbers`,
  `insert`, and `flatten` (see the [CLI contract](../crates/mpdfu-cli/README.md)
  for the global flags and exit codes).

Both frontends build the same job description and run the same implementation,
so identical settings produce identical documents.

## Common concepts

### Inputs and batches

Each command takes one or more input documents. Several inputs form a
**batch**: every document receives exactly the same settings and gets its own
output. A batch continues past failed documents and finishes with exit code
`7`, listing what failed. Inputs are never modified - the output is always a
new file.

### Page ranges

`--pages` selects the pages an operation touches, using the shared 1-based
syntax:

- `all` or nothing - every page;
- `7` - one page;
- `1-3` - an inclusive range;
- `4-last` or `4-` - from page 4 to the end;
- combinations: `1-3,5,8-10`.

Overlay content is added to exactly the selected pages and nowhere else.
Out-of-range or reversed ranges are usage errors before anything is written.

### Outputs and safety

Outputs are deterministic: the same input and tool always produce the same
name (`<stem>-watermark.pdf`, `<stem>-header-footer.pdf`,
`<stem>-page-numbers.pdf`, `<stem>-insert.pdf`, `<stem>-flatten.pdf`), placed
next to the input or in `--out-dir`. An explicit `--out` is allowed with one
input only.

- An existing output is refused (exit `6`) unless `--overwrite` is given.
- `--dry-run` plans and reports outputs without writing anything.
- Writes are atomic: a failed or cancelled run leaves no partial output and
  any existing file untouched.
- `--deterministic` fixes timestamps (and the date placeholder) so repeated
  runs produce byte-identical output.

### Templates and placeholders

Header/footer and page-number text are templates. `{name}` is replaced with:

| Placeholder | Value |
| --- | --- |
| `{page}` | displayed page number |
| `{pages}` | displayed number of the last page |
| `{date}` | current UTC date, `YYYY-MM-DD` |
| `{date:%Y-%m-%d %H:%M}` | UTC date/time with `%Y %m %d %H %M %S %%` |
| `{filename}` | input file name including its extension |
| `{stem}` | input file name without extension |
| `{title}` | document title from the information dictionary (empty when absent) |

`{{` and `}}` write literal braces; unknown placeholders stay verbatim.
Dates are UTC so output does not depend on the machine's time zone, and
`--deterministic` pins them to `2000-01-01`.

### Fonts and text

Text uses the standard Type 1 fonts every viewer ships (Helvetica, Times,
Courier and their bold/italic variants) with `WinAnsi` encoding - no font file
has to be embedded. Characters outside that repertoire (for example CJK text)
are drawn as `?` and reported in a warning; the document is never corrupted.
Text width is estimated from average glyph metrics, so centring and
right-alignment are approximate by a few points.

### Presets and recent settings

`--preset <NAME>` starts from saved settings (explicit flags then override
them), and `--save-preset <NAME>` stores the final settings. Every successful
non-dry run records its settings in the recent list. Presets and history are
plain JSON files in the configuration directory (`--config-dir` overrides it;
the GUI shows the same list). They never contain passwords.

### Passwords

Protected inputs are opened with `--password`, `MPDFU_PASSWORD`,
`--password-stdin`, or the interactive prompt, in that order. Passwords are
never logged, stored in presets, or written to output. A saved copy of an
encrypted input is written **unencrypted** (the result warns about it);
re-encryption belongs to the security tools.

## Watermarks

```
mpdfu watermark report.pdf --text DRAFT --opacity 0.2 --rotation 45
mpdfu watermark report.pdf --image logo.png --scale 0.4 --pages 1
```

- Text or image (PNG/JPEG), exactly one.
- Placement: a preset (`top-left`, `top-center`, `top-right`, `middle-left`,
  `center`, `middle-right`, `bottom-left`, `bottom-center`, `bottom-right`) or
  an absolute anchor with `--x`/`--y`.
- Text: `--font`, `--size`, `--color R,G,B`, `--opacity 0..1`, `--rotation`
  (counter-clockwise degrees).
- Image: `--scale` is the image width as a fraction of the page width; the
  aspect ratio is kept.

## Headers and footers

```
mpdfu header-footer report.pdf --footer '{filename} - page {page} of {pages}'
mpdfu header-footer report.pdf --header 'Quarterly report' --align right \
      --margin-top 24 --size 9
```

`--header` and `--footer` are independent; at least one is needed. Text is
expanded per selected page with that page's number, the document total, the
file name, the title, and the date. `--align` is `left`, `center`, or `right`;
margins (`--margin-top/-bottom/-left/-right`) are in points.

## Page numbers

```
mpdfu page-numbers report.pdf --format '{page}/{pages}' --position bottom-right
mpdfu page-numbers report.pdf --format 'Page {page}' --start 5 --pages 3-last
```

Independent of headers and footers. `--format` defaults to
`Page {page} of {pages}`, `--start` sets the number shown on page 1, and
`--position` places the text. With a page range, only those pages are
numbered, while `{pages}` still reports the document total.

## Inserting content

### Pages

```
mpdfu insert pages report.pdf --source appendix.pdf --position after:2
mpdfu insert pages report.pdf --source appendix.pdf --source-pages 1-3
```

`--position` is `start`, `end` (default), or `after:<N>`. `--source-pages`
limits the imported range. Outlines and form fields are retargeted by the
engine; anything it cannot preserve is reported in the warnings.

### Images

```
mpdfu insert image report.pdf --image chart.png --pages 4 --width 300
mpdfu insert image report.pdf --image logo.jpg --rect 40,700,120,40 --opacity 0.8
```

PNG and JPEG are supported (transparency is composited over white). Place by
explicit rectangle (`--rect X,Y,W,H`), or by preset with `--width`/`--height`
(one dimension keeps the aspect ratio; neither defaults to half the page
width).

### Web links

```
mpdfu insert link report.pdf --url https://example.com --region 72,700,200,20
mpdfu insert link report.pdf --url https://example.com --text 'Read more'
```

`--region X,Y,W,H` or `--text` (first literal match on each selected page;
best effort for simple page text). Only `http`/`https` targets are accepted,
so a link cannot smuggle a script scheme. The annotation is a standard URI
link: the viewer opens it only on an explicit click through the OS handler -
this software itself makes no network connections. `--border-width`,
`--border-color`, `--highlight none|invert|outline|push` control appearance.
By default the link stays clickable; `--flatten` (or the form's flatten
checkbox) bakes it instead.

## Flattening

```
mpdfu flatten report.pdf
mpdfu flatten report.pdf --forms on --links off
mpdfu watermark report.pdf --text CONFIDENTIAL --flatten
```

Flattening converts dynamic content into ordinary page content:

- **form fields** - each widget appearance is painted into its page and the
  field tree, widgets, and interactive form entry are removed;
- **annotations** - every non-widget annotation with an appearance is painted
  and removed;
- **links** - the visible border is painted, then the clickable annotation is
  removed, so a flattened link leaves **zero** dynamic objects while looking
  the same. Links left unflattened stay clickable.

`--forms`, `--annotations`, and `--links` take `on`/`off` (all default `on`).
Documents with XFA form data are refused rather than silently losing the XFA
content. On the insert commands, `--flatten` flattens the result after the
operation (overlay text and images are already static).

## Limits and known behaviour

- Standard-font text covers the `WinAnsi` repertoire; other characters become
  `?` with a warning.
- Text placement is approximate for centring/right alignment; overlays are
  placed in unrotated page space (a page's `/Rotate` is not compensated).
- Opacity uses a PDF graphics state, honoured by conforming viewers.
- Images must be PNG or JPEG; very large images are bounded by a pixel limit.
- Link insertion by existing text understands simple text-showing operations
  and does not search inside form XObjects; use `--region` for exact control.
- Flattening a signed signature field keeps the visible appearance but the
  signature can no longer be validated; this is reported as a warning.
- Saving an encrypted input writes an unencrypted copy (with a warning).
- Everything is local: no network, no telemetry, no upload.
