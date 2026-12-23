# trovato_image_styles

Image styles and image sets: the sizes, crops and formats a site serves its
images in. The plugin owns two configuration tables, both exported and imported
by `trovato config export` and `import`:

- `image_style`: a named effect chain (`scale`, `crop`, `resize`,
  `desaturate`, each with a width and height, and an output format on the
  last). Seeded with `thumbnail` (a 100 x 100 crop), `medium` (500 wide) and
  `large` (1000 wide).
- `image_set`: a named list of widths and formats, for `srcset`, with a ratio
  (`original` or an aspect ratio such as `3:2`), a fit (`scale`, or `crop` to
  the ratio around the picture's centre) and a fallback width. Seeded with
  `card` (400, 800, 1200 at 3:2, cropped), `hero` (960, 1600, 2400),
  `thumbnail` (160, 320 at 1:1, cropped) and `content` (480, 800, 1200,
  1600), each AVIF then the original's own format.

The kernel does the work (`crates/kernel/src/services/image_style.rs` and
`image_set.rs`, `routes/image_style.rs`). While the plugin is enabled it
serves each derivative at `/files/styles/<style>.<version>/<path>`, made from
the original on first request, checked against the original's access on every
request, and stored beside the originals. The version is a hash of the
style's effects, so saving a style gives every derivative a new address; an
old address redirects to the current one, and cron removes the old files. Each
width and format of a set is a style the kernel makes in memory,
`<set>_<width>_<format>`, as it makes `w<width>` styles of any width: neither
writes a row. A derivative is served as the format it is written in; a style
naming no format keeps the original's.

Every image an image look draws is a `<picture>` from its lens's set (`card` in
a card, `hero` in a hero, `thumbnail` in the short lenses, `content`
elsewhere, or the set the look names), and a theme reaches the same markup
with the `responsive_image` filter:

```jinja
{{ file | responsive_image(alt=file.alt, set="card", sizes="50vw") | safe }}
```

The value is a resolved file entry, a `/files/` address or a bare file store
path; any other address is drawn as a plain `<img>`. The gallery spread's
thumbnails draw through the `thumbnail` set.

Without the plugin, an image look draws the original file alone.

## Admin

`/admin/config/image-styles`, under the `administer image styles` permission
the plugin declares, lists every style and set and adds, edits and deletes
them. A style's page previews the newest image the viewer may see through the
effects as the form holds them, before they are saved, and through the saved
style; a set's page draws its `<picture>` of that image and shows the markup a
page emits.

See `docs/design/display.md`, section 5, for the design.
