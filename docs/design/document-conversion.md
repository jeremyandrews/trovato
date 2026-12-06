# Document conversion

`crates/doc-convert` (package `trovato-doc-convert`) turns an uploaded document
into Markdown. It is pure Rust, reads bytes and returns values, and depends on
no kernel, database, Tokio or plugin SDK code. Later runs put it behind a
kernel service and a plugin; this record covers the crate and the command line.

## API

- `DocKind`: `Docx`, `Odt`, `Html`, `PlainText`, `Pdf`.
- `detect(bytes, filename) -> Option<DocKind>`: magic bytes first. `%PDF-` is a
  PDF. A ZIP is a DOCX when it holds `word/document.xml` and an ODT when its
  `mimetype` entry names an OpenDocument text document or it holds
  `content.xml`. The extension only decides the text formats (`html`, `htm`,
  `xhtml`, `txt`, `text`, `md`), with a sniff for `<!doctype html` and `<html`,
  and extensionless text.
- `convert(bytes, kind, &Limits) -> Result<Conversion, ConvertError>`.
  `Conversion` holds `markdown`, `images` (`name`, `mime`, `bytes`) and a
  `Report` (`pages`, `words`, `warnings`).
- `ConvertError`: `TooLarge`, `ZipBomb`, `Malformed(String)`,
  `Unsupported(DocKind)`, `NeedsOcr`. PDF returns `Unsupported` for now.

The converter never modifies its input, never opens a file or a socket, and
returns `Malformed` instead of panicking on bad input (a fixed seed mutation
test holds it to that).

## Limits

| Limit | Default | Checked |
| --- | --- | --- |
| `max_input_bytes` | 10 MiB (the upload cap) | before any parsing |
| `max_uncompressed_bytes` | 100 MiB | declared total, then while inflating |
| `max_zip_entries` | 2000 | before reading any entry |
| `max_compression_ratio` | 100 | per entry, from the headers |
| `max_pages` | 500 | for paginated formats (PDF, a later run) |

A ZIP over the entry, declared size or ratio limit is refused with `ZipBomb`
before anything inflates. Every read also counts the bytes it inflates against
what is left of `max_uncompressed_bytes`, so a header that lies about its size
is caught too. Repeat counts in ODT tables are ignored and spacing runs are
capped, so a few bytes of XML cannot ask for gigabytes of output. An XML part may hold at most 8 million events, a table is cut to 128 columns and 20000 rows with a warning, block quotes nested past 8 levels lose their marks, and a footnote or image cited many times is stored once. HTML nested more than 512 levels (counted by a quick token scan that skips comments, script text and quoted attributes, and ignores closing tags with no open element, because html5ever slows down with depth) is refused as `Malformed`.

## What each format keeps and loses

- **DOCX**: headings (from the paragraph's or its style's outline level, or a
  `Heading N` or `Title` style name), paragraphs, bold, italic, bulleted and
  numbered lists (nesting past 8 levels is shown at level 8), tables, external links, footnotes, embedded
  images (as `![alt](name)`). Lost: colours, fonts, sizes, underline,
  strikethrough, comments, tracked changes (deleted text is dropped),
  headers and footers, text box layout (the text inside a box is kept as its own paragraph), fields, internal anchors, list start
  values. A merged or nested table is flattened (spanned cells become empty
  cells, a nested table's text joins its parent cell) with a warning.
- **ODT**: `text:h`, `text:p`, `text:list` (ordered or not, from the list
  style), bold and italic spans, `text:a`, `text:note` as footnotes, tables
  and `Pictures/` images. The same losses and the same table flattening.
- **HTML**: parsed with html5ever. Headings, paragraphs, emphasis, inline
  code, lists, tables, links, block quotes, `pre` blocks, images by URL.
  `script`, `style`, `iframe`, forms and their controls, `object`, `embed`,
  `svg`, `video` and `audio` are dropped, as is every attribute but `href`,
  `src`, `alt`, `colspan` and `rowspan`. `javascript:`, `vbscript:` and
  `data:` URLs are dropped. Images are never fetched; a warning says so.
- **Plain text**: passed through with `\n` line endings and a byte order mark
  removed; trailing spaces and blank lines are kept. A NUL becomes U+FFFD. Invalid UTF-8 is replaced with U+FFFD and a warning.

Extracted image names are the last path component with anything outside
letters, digits, `.`, `-` and `_` replaced, so a hostile name cannot write
outside the directory the caller chooses.

## Command line

`trovato doc convert <file> [--images-dir DIR] [--report]` prints the Markdown
on stdout, writes images into `DIR`, prints the report as JSON on stderr, and
exits nonzero with one line on any error. It never replaces a file: an image whose name already exists in `DIR` (including the input itself or a symlink) is an error. It is dispatched before the
database, Redis, configuration or logging are set up.

## Dependencies

All pure Rust, permissively licensed and maintained: `zip` (deflate through
`zlib-rs`, the feature set the kernel already uses), `quick-xml`, `html5ever`
and `serde` (for the report).
