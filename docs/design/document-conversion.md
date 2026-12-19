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
  `Unsupported(DocKind)`, `TooManyPages(u32)`, `NeedsOcr`.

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
| `max_pages` | 500 | for paginated formats (PDF); a longer document is refused with `TooManyPages` before any page is read |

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
- **PDF**: `lopdf` parses the file and our own content stream walker reads each page, so every run of text has a position and a font size. Reading order: runs are grouped into lines; a vertical gutter free of text splits a page into a left and a right column (read left then right, with full width lines such as a title closing the band above them); hyphenated line breaks are joined; lines repeated in the top or bottom tenth of most pages (three pages or more) are dropped. Headings: the body size is the most common size by character count, and a short line at 1.2 times that or more is a heading, the largest distinct size `#`, at most three levels. Lines starting with a bullet glyph, `1.`, `1)`, `a)` or `(1)` are list items, nested by indent; numbers restart from 1. Rows of cells on the same x stops for three or more rows become a pipe table; three or more multi cell lines that do not align stay paragraphs with a warning naming the page. Embedded images are kept: JPEG (`DCTDecode`) as it is, raw or Flate 1 to 16 bit gray and RGB samples re-encoded as PNG, each referenced as `![image](pageN-imageK.ext)` at its place on the page. Lost: bold and italic, fonts and colours, text inside form XObjects (warned), rotated text (warned), vector graphics, CMYK, indexed and masked images (warned), annotations and links, footnote structure, a paragraph that continues across a page break (it becomes two), and tables with merged cells or lines. Widths come from the font `Widths` array, else half an em per character, so column and table detection on a PDF with unusual fonts is a best guess. A PDF with no text at all, or whose pages carry images but average under 20 characters of text, is `NeedsOcr`, never an empty success. Masked images are extracted opaque, with a warning naming the page. A PDF that needs a password is `Malformed("encrypted")`; one that opens with an empty user password is read. Streams are inflated against `max_uncompressed_bytes` (over it is `TooLarge`).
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
flate2 on its default backend, `miniz_oxide`, the one the search index needs to
gzip as the pinned Pagefind CLI does; see `zip` in the workspace `Cargo.toml`), `quick-xml`, `html5ever`,
`lopdf` (PDF objects, last released 2026, MIT) and `png` (re-encoding PDF image samples; already in the lock file) and `serde` (for the report).

## The kernel service (B297c)

`services::doc_convert::DocConvertService::convert_file(file_id, options)`
converts a stored file. It reads the file row, checks that the stored MIME type
is one it converts (DOCX, ODT, PDF, `text/plain`) and that `detect` on the bytes
agrees, reads the bytes through `FileStorage::read` (local or S3), and runs
`trovato_doc_convert::convert` through `tokio::task::spawn_blocking` under a
time limit. A panic is caught and becomes `Malformed`; a conversion still
running at the limit is abandoned (its thread cannot be stopped, nothing waits
for it and its result is dropped) and reported as `TimedOut`. Each extracted
image is saved through `FileService::store` as a permanent file owned by the
source file's owner, and its Markdown reference becomes the image's public URL;
an image the site does not accept is dropped from the Markdown with the
reference, never left broken. The source file is only read.

The result is `DocConversion {markdown, images (file ids), report}`. Failures
are `NotFound`, `TooLarge` (input, pages or ZIP limits), `NeedsOcr` (a PDF with
no text layer, its own outcome and not a failure of the file), `Malformed`,
`Unsupported` and `TimedOut`.

### Settings

The site config key `doc_convert` is a JSON object, every key optional:

| Key | Default |
| --- | --- |
| `max_input_bytes` | 10 MiB, the crate's default |
| `max_pages` | 500, the crate's default |
| `time_limit_secs` | 60 |

A caller's options can make `max_pages` and `max_input_bytes` tighter, never
looser, and `save_images: false` drops images instead of saving them. HTML is
not an uploadable type, so conversion of a stored file never sees HTML as a
stored type; HTML conversion stays on the command line.

### The plugin interface

The `doc-convert` host interface (`convert-file`) wraps the service. The
acting user must be able to view the file (the file route's rule); from cron or
the queue worker the plugin must declare `item_background`, else the call is
`denied`. See [plugin-capabilities.md](../plugin-capabilities.md).
