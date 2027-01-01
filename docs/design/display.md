# Trovato Design: The Display Layer (spreads, lenses, looks)

**Status:** Design. Nothing in this record is built yet. It is the reference
the display runs B478b to B478j and the proof run B400g implement, in the
order given under "The plan". Every `path:line` below was checked against
commit `ddfc48d3` of `main`.

A gather finds items; the display layer decides what a visitor sees of them.
It has three parts, each a named, declared, validated thing a site builder
picks from a form: a **spread** lays out a gather's results (a list, a grid, a
table, a carousel), a **lens** is how one item is seen in a context (the full
page, a card, a one line summary), and a **look** is how one field value is
shown (a date as "3 days ago", a number with a currency sign, an image at the
right size). Between the data and the templates sits one pure function, the
**display plan**, which decides what reaches a template; Tera only draws the
tree it returns.

For the render tree, template resolution and the Form API see
[Design-Render-Theme.md](Design-Render-Theme.md). For how a gather is defined
and run see [Design-Query-Engine.md](Design-Query-Engine.md). For theme
settings, palettes and tokens see [themes.md](themes.md).

---

## Names

| Term | What it is | Declared in |
|---|---|---|
| Spread | How a gather's results are laid out: list, grid, table, carousel, gallery, accordion, tabs, masonry, calendar, timeline, A to Z. You gather items, then spread them out. | `<name>.spread.toml`, template under `spreads/` |
| Lens | How one item is seen in a context: `full`, `summary`, `card`, `compact`, `hero`, `embed`, `feed`, `search_result`, or a name a site builder adds. | A name, plus per item type an optional config entity `lens.<item_type>.<lens>` |
| Look | How one field value is shown: a date as relative time, a link as a button, a file as a player. | `<name>.look.toml`, template under `looks/` |
| Image set | Several widths and formats of one image, for `srcset`, built on image styles. | A named list of widths and formats |
| Display plan | The pure step that turns rows, configuration and visibility into the typed tree a template draws. | `plan_display` in the kernel |
| Layout | The named regions inside a lens (`media`, `body`, `aside`). Kept for that meaning only. | A lens layout template |

**Rejected names, and why.**

- *Display*: CSS already has `display`, and the code already has `QueryDisplay`
  (`crates/kernel/src/gather/types.rs:926`), the whole display block of a gather.
  A spread is one key inside it.
- *Layout*: kept for the regions inside a lens, where it means what a designer
  expects.
- *Presentation*: an ARIA role (`role="presentation"`), which spread templates
  will use; one word for two things would make the accessibility rules unreadable.
- *Arrangement*: the runner up; accurate, but long in a form label and a file
  name.
- *Visualization*: implies charts. Charts are a plugin spread, not the core
  idea.
- *Rendition*: other content systems use it for image derivatives; an image
  set is the nearest thing here and is named for what it is.
- *Slot*: taken twice already: theme regions where tiles go
  ([Terminology.md](Terminology.md)) and provider slots
  ([slots.md](slots.md)).
- *Shape* and *Facet*: used in the code. "Shape" names the theme option
  `post_list`'s item shapes ([themes.md](themes.md), part (b)), and "facet"
  is the faceted scoping of exposed filter options
  (`crates/kernel/src/routes/gather.rs`, `crates/kernel/src/gather/field_sql.rs`).

---

## What exists today

Each item here is a fact at `ddfc48d3`. The image problems
that are left are in [KNOWN-ISSUES.md](../../KNOWN-ISSUES.md#images).

### Gather display

- `QueryDisplay` (`crates/kernel/src/gather/types.rs:926`) holds `format`,
  `items_per_page`, `pager`, `empty_text` (`:942`), `header` (`:945`),
  `footer` (`:948`), `canonical_url`, route aliases and a feed.
- `DisplayFormat` (`crates/kernel/src/gather/types.rs:1040`) is
  `Table | List | Grid | Custom(String)`, with no settings of any kind.
  `Custom` (`:1047`) is a template name.
- `QueryField` (`crates/kernel/src/gather/types.rs:398`) is a field name, a
  table alias and a label: nothing says how its value is shown.
- `PagerStyle` (`crates/kernel/src/gather/types.rs:1106`) is
  `Full | Mini | Infinite`. **Bug:** it is stored and never read; every pager is
  drawn the same way by `templates/gather/pager.html`.
- A row is the raw JSON of the query (`row_to_json`) with three keys added by
  the gather service: `url` (`resolve_row_urls`,
  `crates/kernel/src/gather/gather_service.rs:1959`), `author`
  (`resolve_row_authors`, `:1999`) and `files` (`resolve_row_files`, `:2050`).
  Denied fields are dropped by `apply_field_filtering` (`:2531`), one
  `tap_field_access` dispatch per distinct item type, through
  `ItemService::field_access_decisions`
  (`crates/kernel/src/content/item_service.rs:3727`). `includes` add keys too
  (`execute_includes`, `crates/kernel/src/gather/gather_service.rs:3357`).
- A gather that names individual fields (`fields.body`) returns rows keyed by
  each field's result key (`QueryField::result_key`,
  `crates/kernel/src/gather/types.rs:418`), and without `id` or `type` unless
  it selects them. Only a projection of the whole `fields` column keeps a
  `fields` object, its denied keys removed (`apply_field_filtering`,
  `crates/kernel/src/gather/gather_service.rs:2531`).
- The gather page asks `render_gather_with_theme`
  (`crates/kernel/src/routes/gather.rs:850`) for the first template of
  `gather/query--{query_id}.html`, `gather/query--{format}.html`,
  `gather/query.html` (`:861` to `:865`). When none resolves (`:868`) or
  rendering fails, it falls back to `render_gather_content_html` (`:1411`),
  which prints a raw table of the first row's keys (`:1446`).
- **Bug: grid and unknown custom formats print a raw table.** There is no
  `gather/query--grid.html`, so `grid`, and any custom name without its own
  template, resolve to `templates/gather/query.html`, which prints `content`
  (`templates/gather/query.html:22`). Nothing puts `content` in the context, so
  Tera fails and the fallback table is shown. `trovato_media` ships a gather in
  `grid` format (`plugins/trovato_media/migrations/001_gather_queries.sql:33`)
  that hits this.
- **Bug: "Unformatted" cannot be saved.** The gather builder offers
  `unformatted` (`crates/kernel/src/routes/gather_admin.rs:61`), which
  `DisplayFormat` cannot parse, so the save fails with "Invalid display JSON"
  (`crates/kernel/src/routes/gather_admin.rs:454` to `:458`).
- **Bug: header and footer are never printed.** They are kept on save
  (`display_over_stored`, `crates/kernel/src/routes/gather_admin.rs:847`) and no
  stock template or renderer reads them (a theme could, through `query`).
- **Bug: empty text is ignored by the stock templates.** They print a fixed
  "No results found." (`templates/gather/query--list.html:13`,
  `templates/gather/query--table.html:28`) or "No blog posts yet."
  (`templates/gather/query--blog_listing.html:9`); only the fallback and the
  gather tile (`templates/elements/tile--gather_query.html:22`) use
  `empty_text`.
- The gather tile (`render_gather_tile`,
  `crates/kernel/src/services/tile.rs:222`) renders
  `elements/tile--gather_query.html` and ignores the gather's format. Tile
  types are a closed match (`crates/kernel/src/services/tile.rs:178`).

### Items

- An item's fields are drawn by `render_item_fields`
  (`crates/kernel/src/routes/item.rs:894` to `:1235`), one `match` over field
  types (`:960`) that writes HTML strings.
- **Bug: field order.** The loop walks `fields.as_object()`
  (`crates/kernel/src/routes/item.rs:951`). The kernel builds `serde_json`
  without `preserve_order`, so that map is sorted: fields come out in
  alphabetical order of their machine names, not in the item type's field
  order.
- Field types are those of `FieldType`
  (`crates/plugin-sdk/src/types.rs:243`): Text, TextLong, Integer, Float,
  Boolean, RecordReference, File, Date, Email, Compound, Blocks, PageBuilder,
  CategoryReference, Link, List, Telephone, DateTime. There is no image type: an image is
  a File value whose file is `image/*`. (BG15k added Media, whose images are
  media items.)
- Teasers are built four separate ways today:
  - the promoted listing on the front page, `render_promoted_listing`
    (`crates/kernel/src/routes/front.rs:359`), cutting plain text at 200
    characters mid word (`TEASER_CHARS`, `:437`; `teaser`, `:442`);
  - the blog listing template, cutting `field_body` with Tera's `truncate` at
    200 characters (`templates/gather/query--blog_listing.html:35`);
  - feeds, `row_summary` (`crates/kernel/src/routes/feed.rs:1346`), reading the
    first of `SUMMARY_FIELDS` (`:145`) or cutting the body at a word boundary
    within 300 bytes (`SUMMARY_MAX_LEN`, `:137`);
  - the generic row template, title link, date, author and `row.summary`
    (`templates/gather/row.html:6`), used by `query--list.html`.

  A fifth is specified and not built: the theme option `post_list`
  (`crates/kernel/src/theme/settings.rs:112`: `log`, `cards`, `full`,
  `dense`, `titles`, `sections`, `grid`) is validated and stored, nothing
  reads it, and [themes.md](themes.md) says "the kernel picks the item shape",
  one shared teaser.
- Other renderers of items and rows:
  - `render_item_fields` has four callers: the item page
    (`crates/kernel/src/routes/item.rs:561`), the revision preview (`:2944`),
    the latest version view (`:3035`) and the form preview
    (`crates/kernel/src/routes/item_form.rs:157`);
  - a RecordReference field is drawn by `render_reference_field`
    (`crates/kernel/src/routes/item.rs:1457`) through
    `elements/field--record-reference.html`, with an image style named in the
    field definition's `settings.image_style` (`:1479`), a look setting
    stored on the field today;
  - a page builder gather reference hands raw rows to its component template
    (`crates/kernel/src/routes/helpers.rs:1798`);
  - the search page draws its own results (`templates/search.html:33`), and
    when JavaScript runs the client side search in `static/js/scolta.js`
    replaces that list with its own markup.
- **Bug: raw plugin view output.** A `tap_item_view` answer that is a JSON
  string, or an object with an `html` key, is decoded to raw HTML
  (`decode_view_output`, `crates/kernel/src/content/item_service.rs:64` to
  `:77`). `render_plugin_output` (`crates/kernel/src/theme/engine.rs:1739`)
  draws only a JSON render element and returns anything else unchanged
  (`:1741` to `:1746`). The result is appended to `children`
  (`crates/kernel/src/routes/item.rs:576` to `:580`) and printed with
  `children | safe` (`templates/elements/item.html:19`). That contradicts "Why
  no opaque strings" in [Design-Render-Theme.md](Design-Render-Theme.md#why-no-opaque-strings).

### The closest existing mechanism: page builder components

Page builder components already do, for one surface, most of what spreads,
looks and lenses need:

- typed settings: `FieldKind`
  (`crates/kernel/src/content/page_builder_components/schema.rs:63`), with
  `text`, `rich_text`, `number { min, max, integer }`, `heading_level`, `url`,
  `image`, `link`, `select { options }`, `boolean`, `list` and
  `reference { item | gather }`;
- a file format, `<name>.component.toml`, read with `deny_unknown_fields`
  (`RawComponent`, `crates/kernel/src/content/page_builder_components/schema.rs:236`);
- kernel and plugin sources, loaded once at startup, duplicates refused naming
  both sources (`ComponentRegistry::load`,
  `crates/kernel/src/content/page_builder_components.rs:169`);
- values normalised to their declared type before a template sees them
  (`normalize_props`, `crates/kernel/src/content/page_builder.rs:608`);
- output sanitised per component with `Policy::PageBuilder`
  (`crates/kernel/src/content/page_builder.rs:599`;
  `crates/kernel/src/content/filter.rs:621`: class allowed, no `style`);
- stylesheets collected once per page (`crates/kernel/src/content/page_builder.rs:592`);
- no scripts.

One difference matters: an invalid component file stops the server from
starting. The display layer disables a broken definition instead (see
"Plugins").

### Images

- Image styles are served by the kernel (`crates/kernel/src/routes/image_style.rs`,
  `crates/kernel/src/services/image_style.rs`) when the `trovato_image_styles`
  plugin, which owns the `image_style` table, is enabled.
- **Bug: AVIF and WebP sources point at files that are never made.** The
  `responsive_image` filter (`crates/kernel/src/theme/engine.rs:1226`) writes
  `/files/styles/w{w}/{path}.avif` and `.webp` (`:1261`, `:1262`). The style
  route takes everything after the style as the original's path, finds no
  original named `photo.jpg.avif`, and answers 404. A format is chosen only by
  a style's `output_format` effect (`resolve_output_format`,
  `crates/kernel/src/services/image_style.rs:215`).
- **Bug: wrong content type.** A derivative's `Content-Type` is guessed from the
  original's extension (`crates/kernel/src/routes/image_style.rs:143`,
  `guess_content_type` at `:305`), while the bytes are JPEG unless an effect
  names another format (`resolve_output_format` defaults to JPEG). A PNG's
  derivative is JPEG served as `image/png`; a style that writes WebP from a
  JPEG is served as `image/jpeg`.
- `w<width>` styles need no stored row: they are synthesised
  (`synthesize_width_style`, `crates/kernel/src/routes/image_style.rs:287`,
  before B478h; now `image_style::resolve` in
  `crates/kernel/src/services/image_style.rs`).
  The `image_style_url` template function names a derivative of a resolved
  file. No stock template uses `responsive_image`, so its bug reaches only
  themes that do.
- **Bug: stale derivatives.** A derivative is stored beside the originals
  (`derivative_uri`, `crates/kernel/src/services/image_style.rs:58`) and reused
  forever; nothing removes it when its style's effects change.
- **Bug: no admin screen.** `trovato_image_styles` registers
  `/admin/config/image-styles` (`plugins/trovato_image_styles/src/lib.rs:19`)
  and nothing serves it ([BACKLOG.md](../BACKLOG.md) BL-115).

### Taps, cost and caching

- `tap-item-view-alter` (`crates/wit/kernel.wit:639`), `tap-theme` (`:731`) and
  `tap-preprocess-item` (`:732`) are declared and never dispatched
  (`KNOWN_TAPS`, `crates/kernel/src/plugin/info_parser.rs:493`, `:518`, `:519`).
- Drawing a listing makes no plugin calls per row. Field access is decided
  per item type before rendering, not per row. `crates/kernel/tests/performance_test.rs`
  pins statements, cache lookups, plugin calls, host calls, gathers and renders
  per page in exact counts.
- No rendered HTML cache exists in the kernel. Whole anonymous responses can be
  cached at a CDN with tags (`crates/kernel/src/edge_cache/mod.rs`).
- Formal work on `main`: TLA+ models of cache generations and the edge cache
  drain under `verification/tla/`, and a Lean 4 model of the item access rule
  with proofs and a differential test (`verification/Trovato/Access.lean`,
  `verification/Trovato/AccessTheorems.lean`, B400a). There is no Lean model of
  gathers yet.

---

## 1. Settings schema, one mechanism

Spreads, looks, lenses and page builder components share one settings schema:
the page builder's `FieldKind` grows into it. One validator, one normaliser,
one form generator, one proof.

**Kinds.** Every kind the page builder has today stays, with its meaning
(`text`, `rich_text`, `number`, `heading_level`, `url`, `image`, `link`,
`select`, `boolean`, `list`, `reference`). The display layer adds:

| Kind | Value | Notes |
|---|---|---|
| `integer { min, max, step }` | whole number | `number { integer = true }` stays valid and means the same with `step = 1`. |
| `duration` | milliseconds, stored as an integer | Shown and entered in seconds. |
| `spacing` | a token of the gap scale (`none`, `xs`, `sm`, `md`, `lg`, `xl`) | Compiles to `--gap-xs` to `--gap-xl`, which B478b adds to the stock stylesheet as multiples of the existing `--space-scale` (`crates/kernel/src/theme/compile.rs:165`), so a theme's `density` scales them. Never a length. |
| `aspect_ratio` | one of `auto`, `1:1`, `4:3`, `3:2`, `16:9`, `21:9`, `2:3`, `3:4` | A fixed list. |
| `color` | a theme colour token name (`text`, `surface`, `accent`, `muted`, and whatever else the theme's palette defines) | Never a colour value. The palette, light or dark, decides the colour. Palette token sets are themes part (d), not built yet (`crates/kernel/src/theme/settings.rs:246`); until then the stock tokens are the only names. |
| `field { types }` | a field machine name of the row's item type, of one of the listed field types | Checked against the type when the configuration is saved. |
| `lens` | a lens name | Must exist. |
| `look` | a look name | Must exist and accept the field's type. |
| `image_set` | an image set name | Must exist. |
| `responsive<T>` | `{ base, sm, md, lg, xl }`, each a `T` | `base` is required; the other keys are optional and inherit from the next smaller one. The keys are the breakpoints the theme declares. |

The design's `gather` and `item` references are the existing `reference`
kind with `target = "gather"` or `"item"`.

**Breakpoints.** A theme declares its breakpoints in `theme.toml` as a subset
of `sm`, `md`, `lg`, `xl` with a width each; `base` is always there. The stock
theme declares all four. A `responsive` value naming a breakpoint the active
theme does not declare is kept and folded into the next smaller declared one
when the plan reads it.

**Rules.**

- *Strict on write, lenient on read.* A save (admin form, config import,
  stage publish) refuses any invalid value or unknown key, naming it. A stored
  value that has stopped being valid (a theme changed, a look removed) is read
  as its default with a logged warning, never as an error page. When that
  replacement leaves a declared constraint broken, every setting the
  constraint names is reset to its default, which satisfies it by the rule
  below.
- *Every default validates.* A definition whose defaults fail their own schema,
  or do not satisfy its constraints together, is refused when the definition
  is loaded.
- *Unknown keys never reach a template.* Normalisation builds the template's
  settings from the schema, not from the stored object, as `normalize_props`
  does today.
- *Constraints are declared, not coded.* A definition may declare
  cross setting rules in a closed vocabulary: `requires` (if `a` is true, `b`
  must be true), `forces` (if `a` is true, `b` is set to a value and its
  control is disabled), `excludes`, and `min_le_max`. Carousel autoplay
  `forces` a visible pause control (WCAG 2.2.2, Pause, Stop, Hide); the file
  look's autoplay `requires` muted.
- *Heading levels are relative.* A `heading_level` setting in a spread, lens
  or group is an offset from the heading level of the place it is drawn: on
  a page under its `h1` a spread starts at `h2`, in a tile under an `h3` title
  at `h4`, inside a referenced item one below its parent. The plan resolves it
  and clamps at `h6`, so an outline is never broken (WCAG 1.3.1).
- *Display strings are translatable.* Labels, empty text, header, footer, tab
  and group labels and custom "Read more" text in display configuration carry
  per language values beside the source text (`translations.<lang>.<key>`) and
  fall back to it. Text a template ships goes through `t()` as today.
- *Forms are generated on the server* with the Form API
  ([forms-pipeline.md](forms-pipeline.md)), one element per setting, so they
  carry CSRF, validation messages, `tap_form_alter` and the admin form
  templates like every other form. A `responsive` setting is one fieldset with
  one control per declared breakpoint.

No plugin adds a setting kind before 1.0.

### Where it is (B478b)

The schema is `crates/kernel/src/settings_schema/`:

- `kind.rs`: `FieldKind`, the kinds above, and `RawField`, the one TOML
  reader. The page builder's eleven kinds moved here unchanged in name, keys
  and serialized shape; `content::page_builder_components::schema` re-exports
  them. A component or page root file is read with `Surface::PageBuilder`,
  which refuses the display kinds with the message it always gave for an
  unknown type, because the editor has no control for them yet. A
  `responsive` setting names its inner kind with `of` and takes that kind's
  keys beside it (`type = "responsive"`, `of = "integer"`, `min = 1`); the
  inner kind is one that holds a single value (not `rich_text`, `image`,
  `link`, `list`, `reference` or `responsive`).
- `validate.rs`: `check_value`, the one value check, which the page builder's
  save check and `SettingsSchema` both call, and `check_shape`, the exact
  object shapes (an image's `src`, `alt` and `decorative` and nothing else)
  that only display settings require, since stored pages may carry keys an
  older editor wrote. `ValidationContext` carries the theme's tokens, the
  row's item type fields, the field type a look draws, and the lens, look and
  image set registries; a registry that does not exist yet (`None`) accepts
  any well formed name.
- `constraint.rs`: `requires` (also written `implies`), `forces`, `excludes`,
  `min_le_max` and `requires_one_of`, as data, numbers compared by value. A
  `forces` rule sets its setting on save and on read, and the form draws
  that control disabled showing the forced value while the stored trigger
  holds; the defaults must keep it as they stand.
- `mod.rs`: `SettingsSchema`. `new` refuses a schema whose defaults fail
  their kinds or constraints (a list's entry defaults included), naming the
  setting; `validate` is strict on write, requires every required setting
  to be given, and returns the settings with optional defaults filled in; `read` is lenient
  and logs each replacement once; `resolve_responsive` folds a breakpoint the
  theme does not declare into the next smaller one; `resolve_heading_level`
  makes a display's heading level relative.
- `form.rs`: `build_form` and `values_from_post` on the Form API, inputs
  named by path (`per_row.md`, `items.0.title`, `hero.alt`) so `form_errors`
  places each refusal beside its control; a posted name that is not one of
  the form's inputs is refused, naming it. A value for a breakpoint the theme
  does not declare rides through the form as a hidden input, and a stored
  list entry carries a hidden mark so an entry of unticked checkboxes is
  kept while the empty new row is not. `render_and_submit`
  is the test helper that renders a schema's form and posts it as a browser
  would.

The theme declarations the token kinds read are `crates/kernel/src/theme/tokens.rs`:
`[breakpoints]` (`sm`, `md`, `lg`, `xl`, widths in pixels, any subset),
`[gap_scale]` (rem per gap token) and `color_tokens` (names beside `text`,
`surface`, `accent` and `muted`) in `theme.toml`, all optional, inherited
along `base`. The gap token names are fixed for every theme, so a default
that names one is valid in every theme; `static/css/base.css` defines
`--gap-none` to `--gap-xl` as the stock widths times `--space-scale`. A
theme's own `[gap_scale]` widths are read and checked but not yet written
into the per site sheet (`theme::tokens::gap_custom_properties` is ready for
it); until a later run compiles them, a theme that changes a width sets the
custom property in its own stylesheet.

Two departures from the text above. The aspect ratio list is the table's
eight values, a superset of the six the B478b prompt named. A display
setting's `heading_level` is an offset only through `resolve_heading_level`,
which the display plan (B478c) calls; the value stored is still 2 to 6, so
one kind serves both page builder components (absolute) and displays
(relative). Translatable display strings belong to the configuration
entities that store them (B478c onward), not to the schema.

---

## 2. Looks

A look is declared in `<name>.look.toml`: a label, the field types it accepts,
its settings schema, and a template under `looks/`. The template receives the
normalised settings and the field's values already prepared by the plan
(formatted text, resolved references, image set sources), never the stored
JSON.

**Generic per field settings**, applied by the kernel around every look, so no
look implements them:

- label position: `above`, `inline`, `hidden`, `visually_hidden`;
- multiple values: `all`, or `first` N with an `offset`; joined by a separator
  or as a list (`ul`, `ol`);
- hide when empty (on by default): no wrapper, no label;
- a CSS class from the look's declared classes.

**Catalogue.** Each row's first look is the default for that field type.

| Field type | Looks | Settings |
|---|---|---|
| Text | `text_plain`, `text_trimmed`, `text_linked` | Trim by characters or words, always at a word boundary, with an ellipsis; link to the item. |
| TextLong | `text_formatted`, `text_trimmed_formatted`, `text_summary_or_trimmed` | Through the field's own text format; trimming keeps markup balanced; summary or trimmed uses a summary field when the type has one. |
| Integer, Float | `number`, `number_compact`, `percent`, `currency` | Thousands separator by locale, scale (decimals), prefix and suffix; compact (1.2k); percent; currency code. |
| Boolean | `boolean_label`, `boolean_icon`, `boolean_if_true` | Label pair (Yes/No or custom); icon with a text alternative; shown only when true. |
| Date | `date`, `date_custom`, `date_relative`, `date_iso`, `date_range`, `date_badge` | Preset (short, medium, long); custom pattern from a fixed token set; relative ("3 days ago") with granularity and a `<time datetime>` always present; ISO 8601; a range from a start and end field with same day collapse; a calendar badge (day over month). |
| DateTime | `datetime` | The wall clock time in the field's own zone with the zone's abbreviation (`Tuesday 1 December 2026, 22:00 EST`), in a `<time>` element carrying the UTC instant. A template can read `value`, `zone` and `utc`. |
| Email, Telephone | `contact_link`, `contact_plain` | `mailto:` and `tel:` links, or plain text. |
| Link | `link`, `link_button`, `link_url` | Title or URL as text, trim, `rel` (`nofollow`, `noopener`, `sponsored`, `ugc`), new tab (adds `noopener` and a visually hidden "opens in a new tab"); as a button styled link; the URL only. |
| List | `list_label`, `list_key`, `list_chips` | The allowed value's label, its key, or chips. |
| File | `file_link`, `file_table`, `media_player` | Link with size and type; a table of files; an `<audio>` or `<video>` player with controls, autoplay only when muted, captions from a sibling file when present. |
| File (image), several values | `image_carousel`, `image_gallery` | The `carousel` and `gallery` spreads drawn over one field's values, with their settings and behaviours. |
| File (media) | `media_figure` | An image as a `<figure>` whose `<figcaption>` holds a caption field (through its text format) and a credit field, with an alt text field for the `alt`; any other file as a link with its size. |
| Media | `media`, `image` and the other image looks, `file_table`, `media_player` | Each media item by what it holds: an image with its own alt text, through the look's image style or else the field's; a document as a link with its size; audio and video as a player, with a link to the transcript under it; a remote video as a link. `media` has `image_style` and `link`. A media item that is gone, or that the viewer may not see there, is skipped. |
| File (image) | `image`, `image_background`, `image_url` | Image set; link to the item, the file or a lightbox; with a lightbox, the `sequence` (this image, or the page) and `group_label` (none, or the group heading the image sits under); `loading` lazy or eager; `fetchpriority`; caption from a chosen field; as a background (with the image's alt text as a visually hidden caption when not decorative); the URL only. |
| A place: a plugin kind with `lat` and `lon` parts, or a Float latitude beside a Float longitude | `open_in_maps`, `map` | A disclosure button (the place name, or a number from the row) opening plain links to the place in Apple Maps and Google Maps (each can be switched off) and optionally OpenStreetMap, each with driving directions from an optional start (`origin_latitude`, `origin_longitude`, `origin_label`); `latitude_field`, `longitude_field` and `label_field` name the fields. B547. `map` draws the places on a movable map whose markers open the same menu, with `height`, `zoom`, `menu` and `numbered` ("Maps", B627). |
| RecordReference | `reference_label`, `reference_lens`, `reference_id`, `reference_chips` | Linked or plain label; rendered through a chosen lens; the id; chips. |
| CategoryReference | `category_label`, `category_link`, `category_chip`, `category_trail` | Label, linked label, chip, the hierarchy trail from the root. |
| Compound, Blocks, PageBuilder | `compound`, `blocks`, `page_builder` | Today's renderers (in `render_item_fields` and `render_page_builder_field`, `crates/kernel/src/routes/helpers.rs:1697`), wrapped as looks with no settings in 1.0. |

**Behaviours.** A look or a lens group that needs script (the image lightbox,
`tabs` and `accordion` groups, `image_carousel`) names a kernel behaviour, one
of a closed set of same origin ES modules the kernel ships: `lightbox`,
`tabs`, `accordion`, `carousel`, `load_more`, `show_more`, (B547)
`open_in_maps` and (B627) `map`, which brings `open_in_maps` with it. Looks and lens
layouts ship no module of their own; a spread may ship one (section 4). Each
behaviour is attached once per page, only where used.

**Records and computed columns.** A gather can return records, kernel
columns and aggregates as well as items. The plan types every column from the
gather definition: an item field by its item type, a record field by its
record type, a kernel column (`title`, `created`, `status`, a user's `name`)
from a fixed table, `count` as Integer, `min`, `max` and `group_by` keys as
the column they read, `sum` and `avg` as Float. A column with no known type
can only use `text_plain`. The `field` setting kind resolves against this row
schema, not only against an item type.

**Migrating field settings.** A RecordReference field's `settings.image_style`
becomes the lens configuration of that field in `full`: the
`record_reference_template` look that draws it today, with the style as its
`image_style` setting, so the item page stays byte identical. A site builder
who wants the target drawn through a lens chooses `reference_lens` with an
image look on that style. The field setting is still read for one release.

**Referenced items are access checked first.** A referenced item reaches
`DisplayInput` only after the viewer's item access allows viewing it, the
check `render_item_fields` makes today through `filter_viewable`
(`crates/kernel/src/routes/item.rs:1314`). A target the viewer may not view
contributes nothing: no label, id, image or lens, in every look and on every
fallback path, as if the reference were empty. Field visibility then applies
to the targets that remain.

**One traversal budget.** Every way one item's display reaches another counts
against one depth and one path: a reference drawn through a lens
(`reference_lens`, and a compound or block that contains one), and a page
builder gather reference, whose rows are drawn through a lens. The path holds
the items and the gathers on it. At depth 3, or when the next step is an item
or gather already on the path, a reference to an item renders with
`reference_label` (if the target is viewable) and a gather reference renders
nothing. Each gather runs at most once per request for a given definition and
page; a second use reads the first result. All of it is decided while
`DisplayInput` is loaded and in the plan, so a template can never recurse.

---

## 3. Lenses

A lens is a name. For each item type it may have a configuration, a config
entity of type `lens` with id `<item_type>.<lens>` (shown as
`lens.<item_type>.<lens>`), exported, imported and staged like every other
config entity ([stage-workflow.md](stage-workflow.md)). With no stored
configuration the kernel generates the default below from the type's field
list, so every lens works for every type the moment the type exists.

A lens configuration holds:

- `fields`: ordered entries, each a field (or a pseudo field: `title`,
  `created`, `changed`, `author`, `type`, `read_more`), its look, the look's
  settings, the label position, and an optional group and layout region;
- `groups`: named groups of fields, each a `section` (with a heading level),
  `details` (a disclosure, open or closed), `tabs` or `accordion` (several
  groups that share a container);
- `layout`: one of `stack`, `media_left`, `media_top`, `overlay`,
  `two_column`, each a template under `lens/layouts/` with named regions
  (`media`, `header`, `body`, `aside`, `footer`). Below the theme's `md`
  breakpoint every layout falls back to `stack`.

**Core lenses**, with the default the kernel generates for a type:

| Lens | Default | Used by |
|---|---|---|
| `full` | Every field in the type's field order, with today's markup. | The item page. |
| `summary` | Title linked, date, author, the summary field or the body trimmed to 200 characters at a word boundary, a "Read more" link. | The blog listing and the promoted front page list. |
| `card` | First image field (image set `card`), title linked, summary trimmed to 160 characters. | Grid and carousel spreads. |
| `compact` | Title linked. | Dense lists, A to Z, tiles. |
| `hero` | First image as background, eager and `fetchpriority="high"`, title and summary overlaid. | A first row, a page builder hero. |
| `embed` | Title, first image, summary, in a bordered box. | An item referenced inside another. |
| `feed` | Title, summary; the body too when the feed asks for full content. | RSS and Atom. |
| `search_result` | Title linked, highlighted excerpt, type, date. | The server drawn search page, and the client side results. The excerpt and its highlighting depend on the search terms, so they stay query time work (the server's snippet renderer, Pagefind's excerpt in the browser). What the lens decides beyond them (which fields show, their looks' text, such as the formatted date and the type label) is written into the index as each item's result metadata by B478d, and the client draws title, metadata and the query time excerpt in the lens's order. No rendered markup is stored in the index. The server drawn page loads the results' items, in one batch and cut by the viewer's item and field access, only for a type whose lens names an item field. |

Site builders add lens names in the admin (for example `sidebar_teaser`); a
new name starts with the `summary` default for every type.

**Templates.** A lens renders through the first of
`lens/<lens>--<type>--<id>.html`, `lens/<lens>--<type>.html`,
`lens/<lens>.html`. The item page keeps its existing suggestions
(`elements/item--{type}--{id}`, `elements/item--{type}`, `elements/item`)
around the `full` lens, so no theme override breaks.

**Moving what exists.** The front page promoted list, the blog listing
template, the generic row template and the theme `post_list` shapes move onto
`summary` (and `card`, `compact` as the shape asks); feeds move onto `feed`.
The teaser cuts listed under "What exists today" become one: the `text_summary_or_trimmed`
look. The item page renders through `full`.

**`full` is byte identical, in field order.** The B478c test renders every
item of the generated site through the old `render_item_fields` with its loop
taken in the type's field order and through `full`, and requires the same
bytes. Order is the one intended change: today's alphabetical order is the
field order bug, not a contract.

**Plugin view output.** `tap_item_view` stays where it is: dispatched once by
the item page, before the plan runs, never per row of a spread and never by
the plan. Its output keeps reaching the page, but a string answer is
sanitised with `Policy::Display` (section 6) before it is printed, and a
render element is drawn as today. Markup the policy does not allow (a form,
an inline handler, a `style`, a script other than structured data) is removed;
a plugin that needs a form uses the Form API. This covers both `children` and
`plugin_output` (`crates/kernel/src/routes/item.rs:703`), and every caller of
the item field renderer moves onto `full`: the item page, the revision
preview, the latest version view and the form preview. This closes the gap
with "no opaque strings".

**The undispatched view taps.** `tap-item-view-alter`, `tap-preprocess-item`
and `tap-theme` stay declared and undispatched in 1.0: the contract is frozen,
so they are not removed, and the display layer gives their use cases a
declared form instead (lens presets, layouts and template overrides). Any
later dispatch happens outside the plan, so "no tap is called by the plan"
stays true.

### Where it is (B478d)

The catalogue above shipped as written, with these paths and differences:

- **Declarations.** `crates/kernel/looks/<name>.look.toml`, 52 of them,
  compiled in (`looks.rs`, `kernel_looks!`) and read with
  `deny_unknown_fields`: `label`, `accepts` (type names, plus the pseudo
  fields `title`, `type`, `author`, `read_more`, `excerpt`), `draw`
  (`kernel` for the looks that wrap the item page's renderers, a template
  otherwise), `values` (`each` or `all`), `behaviour`, `classes`, and the
  settings schema of section 1. `looks::load` takes a list of sources, so
  plugin looks (B478i) are a second source; a name declared twice is refused
  in both, naming both sources. Templates are `templates/looks/<name>.html`;
  the template lint allows `| safe` only on a prepared `value.html`.
- **Prepared values.** `prepare.rs` turns stored values into what each
  template look prints (text, addresses, formatted numbers and dates, and
  markup only for text through its own format or a search snippet);
  `format.rs` holds the trimming (`trim_text`, `trim_html`, balanced and
  entity aware) and the locale formatting. The plan reads no clock: the
  request time is `Context::now`, in a fragment cache key only when a field
  draws a relative date.
- **Generic settings.** `LensField` carries `values` (`first`, `offset`,
  `join` separator, `ul` or `ol`, `separator`), `hide_empty`, `class`,
  `label_text` and `translations` (per language, the label and any text
  setting). A field may be listed twice under two different looks (the
  `feed` lens's summary and content are both the body).
- **Lenses.** `lens.rs` holds the eight core lenses and their generated
  defaults; a stored configuration may name any well formed lens, which is
  how a site builder adds one (`lens_names` lists the kernel's and the
  stored ones). `full` keeps the item page's own look per value when a field
  names none, so it stays byte identical; every other lens uses each type's
  first catalogue look. The `summary` and `feed` summaries are plain text
  (`text_summary_or_trimmed` with `plain`), as both teasers they replaced
  were: a cut never leaves a tag open. Lens templates are
  `templates/lens/<lens>.html`; a `full` row in a list uses
  `lens/full--in-list.html` (a linked heading over the fields).
- **Listings.** `listing.rs` draws rows through a lens in one batch (files,
  referenced items, category terms with their pages and trails, link
  aliases), resolving each type's lens once and each row's template from
  the theme's templates directly. `post_list.rs` reads the theme's
  `post_list`: `log` and `sections` draw `summary`, `cards` and `grid`
  `card`, `dense` and `titles` `compact`, `full` `full`; the list image only
  in `log`, `cards`, `sections` and `grid` with `featured_images` on;
  `titles` grouped by year, `sections` by up to four categories with the
  rest after them under no heading. The front page's promoted list
  (`routes/front.rs`), every item gather in `list` format
  (`routes/gather.rs`, printed by `gather/query--blog_listing.html` and
  `gather/query--list.html` as `post_list`), feeds (`routes/feed.rs`,
  `EntryText::from_lens`: the first field is the summary, the rest the
  content) and the search page (`routes/search.rs`) draw through it.
  `gather/row.html` remains for a list of rows that are not items.
- **Search index.** `cron/pagefind.rs` writes the `search_result` lens's
  fields other than title and excerpt as `lens_<field>` metadata, their
  order as `lens`; `static/js/scolta.js` draws them in that order in place
  of the type badge and the raw date.
- **Typed columns.** `columns.rs` types every key of a gather's rows
  (`row_schema`) and limits an untyped one to `text_plain`; spreads (B478e)
  are its first reader.
- **Behaviours.** `behaviour.rs` and `static/js/behaviours/*.js`; a page
  attaches the modules its tree needs through `display_behaviours` in
  `base.html`.
- **The RecordReference migration** is as "Migrating field settings" in
  section 2 records it: the look that drew the field,
  `record_reference_template`, with the style as its `image_style` setting.
- **Images** drew the original file (or the named image style, when the
  image styles plugin is enabled to serve it) until image sets; B478h reads
  `image_set` and draws each image through its set (section 5, "Where it is
  (B478h)").
- **Alt text.** An image whose file has no alt text is decorative
  (`alt=""`), unless it is the only content of a link (`link` set to
  `item`, `file` or `lightbox`), when the item's title names the link.
- **Links.** `link_url` and `link_button`, opening a new tab, say so to
  screen readers (`opens in a new tab`, translated). The default `link`
  look does too once any of its settings departs from the defaults; with
  none set it is drawn exactly as `full` drew it before, without the hint,
  so `full` stays byte identical.
- **Teasers draw only what they name.** Stored values no field declares are
  appended to the generated `full` lens only; a teaser lens never draws
  them. A summary entry whose body the item lacks or the viewer may not
  see is drawn from its `summary_field` instead. Within one listing, a row
  storing its text as `body` and another as `field_body` both show it.
- **Category labels in lists** (`category_*` looks, `sections`) come from
  one batched load that honours the tenant and owned vocabulary rules
  (`listing::load_terms`).

---

## 4. Spreads

A spread is declared in `<name>.spread.toml`:

| Key | Meaning |
|---|---|
| `label`, `description` | For the admin. |
| `rows` | `items`, `records` or `both`. |
| `row_mode` | `lens` (each row is an item drawn through a lens), `fields` (each row is a list of field values drawn through looks), or both allowed. |
| `settings` | The settings schema (section 1). |
| `template` | Under `spreads/`. |
| `stylesheets` | Relative `.css` paths, as for components. |
| `module` | At most one same origin ES module. |
| `classes` | The classes its templates and settings may add. |
| `cell_width` | One cell's width as a part of the content region, for image `sizes`: a fraction (`1/3`), one over an integer setting (`1/columns`), or a fraction per breakpoint (`{ base = "1/1", md = "1/2" }`). See "The width of a cell". |

**Gather display.** `QueryDisplay` gains, by addition:

```json
{
  "spread": { "name": "grid", "settings": { "columns": { "base": 1, "md": 3 } } },
  "row": { "lens": "card" }
}
```

A row may change lens for the first rows: `"row": { "lens": "summary",
"first": { "count": 1, "lens": "hero" } }`, the lead story of a news front
page. A gather tile or page builder reference may set an `offset` to skip
rows another spread on the page already shows (the gather definition gains
`offset` by addition).

With `row.lens`, the gather service always selects `id` and `type`, whatever
fields the gather names, and the visible fields of the rows' items are loaded
in one batched statement (counted in section 7), so a lens is never drawn
from a partial row.

Rows may instead be fields: `"row": { "fields": [ { "field": "fields.price", "look": "currency",
"settings": { "code": "EUR" }, "label": "Price" } ] }`.

`format` keeps working for one release and is read as a spread: `table` as
`table` with `fields` rows from the gather's fields, `list` as `list` with the
`summary` lens when the rows are items (the base table is `item` and the
gather has no `group_by` or aggregate), and otherwise as `list` with `fields`
rows over the projected columns, so record and aggregate lists keep their
values, grouping and row count, `grid` as `grid` with the `card` lens, and `custom` as a
`legacy_template` spread that renders the named template with today's
context. The gather builder offers spreads instead of formats and writes
`spread`; `Unformatted` becomes `list` with style `plain`. `format` is
contracted in the following release
([upgrades-and-probes.md](upgrades-and-probes.md#3-the-compatibility-rule-expand-then-contract)).

**Elsewhere.** A gather tile and a page builder gather reference use the
gather's spread by default and may override it (spread, settings, lens) in
their own config. The theme `post_list` option becomes a choice of spread and
lens pairs: `log` and `full` a `list`, `cards` and `grid` a `grid` with
`card`, `dense` and `titles` a `list` with `compact` (`titles` grouped by year),
`sections` a `list` with `summary` grouped by category, groups ordered by
their newest row and limited to four. The `summary` and `card` defaults carry
the first image field, and the theme's `featured_images = off` class hides it
in lists, as [themes.md](themes.md) specifies today; no per theme lens is
needed.

**The width of a cell.** `cell_width` is a closed grammar, checked when a
declaration loads and when the builder saves a display:

```
cell_width = part | { breakpoint: part, … }     # "base" is required in the map
part       = "n/d" | "1/<an integer setting>"   # 1 <= n <= d <= 12; the setting not in a map
```

A breakpoint is `base` or one the theme declares (`sm`, `md`, `lg`, `xl`), and
a part holds from it up. A display may carry its own `cell_width`, which wins
over its spread's, for a theme or a template that lays one gather out
differently. The part is of the **content region**, never of the viewport, and
three widths are multiplied for an image's `sizes`:

1. the region: the viewport, no wider than the theme's page
   (`[page_layout] content_max`), less every declared sidebar that stands beside
   the content at that width and holds a tile on this page. A tile's own
   region, when it is a sidebar, is that sidebar's width;
2. the cell's part of it, at each breakpoint;
3. the column of the lens layout the image is drawn in (`media_left`,
   `two_column`), and of every lens it is nested in.

Gaps and padding are left out, so `sizes` errs wide: a browser may fetch one
width more than it needs, never one too few. The one exception is a reader who
changed their browser's own text size: the widths are written in pixels, for
the usual 16, while most themes lay out in `rem`, so with larger text a cell
can be wider than `sizes` says.

**Items per page.** A display may let the visitor choose the page's size from
a closed list the site builder writes:

```json
{ "items_per_page": 10, "page_sizes": { "sizes": [25, 50], "all": true } }
```

The gather's own size is always one of the choices, as the site's cap when it
is larger than that. "All" is offered only when
it is true: when every result fits under the site's cap (`gather_show_all_cap`,
200 unless changed, at most 1000). On a longer list the same choice is the
cap's own number, and the pager reaches the rest. The choice is a select in
the exposed form and travels as `?per_page=`, so it needs no script, is part of
the address (and so of the edge cache key) and stays in every pager link; the
gather's own size is written without the parameter, so one page has one
address. A number the gather does not offer is ignored.

**One link a card.** `"row": { "lens": "card", "card_link": true }` makes the
whole card a link: the title's link is stretched over the card by the
stylesheet, and no other link to the item is drawn in it. There is one link in
the page and one stop in the tab order, named by the title; every other link or
control in the card is raised above it and stays reachable; links never nest.
A lens that does not draw the title keeps its own links.

**The kernel wrapper**, drawn around every spread so none implements it:

- grouping by one or more fields in order, each with a transform (`none`,
  `first_letter`, `year`, `month`, `day`), a relative heading level, an order
  (by key, or by the group's newest row) and an optional limit on the number
  of groups; a group split across pages repeats its heading;
- `header` and `footer`, through `filtered_html`, and a title, each able to
  use a closed set of tokens: `{term.label}`, `{term.description}`,
  `{argument}`, `{total}` ("Posts in Sport");
- the exposed filter form, above the results or placed in a tile, with a
  reset link, and the exposed sorts below;
- a result summary ("Showing 21 to 40 of 312"), as a live region only when the
  results change in place;
- empty behaviour: `empty_text` for a list with no content, `no_matches_text`
  when a visitor's exposed filter is what emptied it, both through
  `filtered_html` and each with a translation per language
  (`"translations": { "it": { "empty_text": "…" } }`), or hide the whole
  spread. A gather tile may instead hide only its title while it has no rows
  (`hide_title_when_empty`);
- a pager: `none`, `full`, `mini`, `load_more`, `show_more` (N rows, then a
  button revealing the rest already on the page). `load_more` is a real link
  to the next page, which the module enhances to append rows and move focus to
  the first new one. `PagerStyle::Infinite` reads as `load_more`; there is no
  infinite scroll, which strands keyboard users and footers.

**Core spreads.**

| Spread | Rows | Settings |
|---|---|---|
| `list` | lens or fields | `ul`, `ol` or plain `div`s; separator. |
| `grid` | lens | Columns per breakpoint, gap, aspect ratio for media, equal heights, alignment. |
| `table` | fields | Sortable columns (links to the exposed sort, with `aria-sort` on the sorted header), default sort, sticky header, caption (required, may be visually hidden), stack into cards below a breakpoint, column priority (low priority columns hide first). |
| `carousel` | lens | Loop, arrows, dots, slides per view per breakpoint, slides per move, slide or fade, peek, autoplay (off by default) with interval, always stopped on hover and focus (below), a visible rotation control forced by autoplay, count ("3 of 12"). |
| `gallery` | lens or image field | Thumbnail grid with a lightbox dialog: keyboard, swipe, captions, focus trap, counter, loop. Sequence: this gallery, or every lightbox image on the page set to the page (B547); the group label above the caption. |
| `accordion` | lens | Heading field, heading level, one or many open, first open. |
| `tabs` | lens | Tab label field, automatic or manual activation, horizontal or vertical orientation, the breakpoint below which tabs become an accordion. |
| `map` | lens | Numbered cards beside a map with a pin for each, one list and map per group (B628, "A list with its map" below): place field, the map's side on wide screens, its height, numbers, the directions menu. |
| `masonry` | lens | Columns per breakpoint, gap; CSS columns, reading order kept top to bottom. |
| `calendar` | lens | Month, week or agenda; start and end date fields; first day of week; previous and next as links. Pages by date window, not by count (below). |
| `timeline` | lens | Date field, alternate sides, group by year. |
| `a_to_z` | lens | Letter field, letter bar linking to groups, empty letters shown disabled. |

**Exposed sorts.** The gather definition gains `exposed_sorts` by addition: an
allowlist of fields, each with its allowed directions and label. The visitor's
choice travels as `sort` and `order` query parameters, is validated against
the allowlist (anything else is the default sort), and is part of the URL, so
the edge cache keys it already. The table's sortable headers and a "Sort by"
select in the exposed form both use it.

**Paging by window.** A spread may declare `paging = "date_window"` (calendar)
or `paging = "letter"` (A to Z with a letter per page). The wrapper then
replaces the pager: the window is a URL argument (`?month=2026-12`,
`?letter=m`), added to the gather as a filter on the declared field(s), and
every row in the window is shown up to a cap (500), with a notice when the
cap is hit. An item spanning several days appears on each day between its
start and end, clipped to the window. The letter bar's enabled letters come
from one extra statement, the distinct first letters of the filtered set.
Each costs a constant number of statements, whatever N is.

Kanban and chart spreads are plugins, within the same walls: a chart is
drawn as SVG from data by its module. A plugin that draws a map of its own
uses the kernel's markup and its one tile server ("Maps" below); it cannot
widen the site's Content Security Policy to another.

**Accessibility, every interactive spread.** Each follows its WAI ARIA
Authoring Practices pattern:

- *Carousel.* The container is a `section` with
  `aria-roledescription="carousel"` and a label; each slide a `role="group"`
  with `aria-roledescription="slide"` and a label "N of M". With dots it is
  the tabbed carousel pattern (dots are tabs, slides tab panels); without,
  the basic pattern with previous and next buttons. With autoplay, the
  rotation control (a button, "Stop slide rotation" and "Start slide
  rotation") is the first focusable element; rotation stops whenever focus
  enters the carousel or the pointer is over it, and after focus has entered,
  stays stopped until the visitor presses the control. The slide container
  has `aria-live="off"` while rotating and `"polite"` otherwise. With several
  slides in view the count reads "Slides 4 to 6 of 12".
- *Tabs.* `tablist`, `tab`, `tabpanel` with `aria-selected` and
  `aria-controls`; one tab in the tab order (roving `tabindex`); Left and Right
  (Up and Down with `aria-orientation="vertical"`), Home and End; arrows
  reverse on right to left pages; manual activation by default. Orientation is
  its own setting; on narrow screens the one behaviour is the accordion: below
  the spread's chosen breakpoint (`md` by default), tabs are drawn as the
  accordion below.
- *Accordion.* Each header a `button` with `aria-expanded` and
  `aria-controls` inside a real heading; a panel is a `region` labelled by
  its header only when there are six or fewer; when only one may be open, the
  open header's button carries `aria-disabled="true"` if it cannot be
  collapsed.
- *Dialog* (the lightbox). A native `dialog` opened with `showModal()`:
  `aria-labelledby` the caption or "Image N of M", focus moves to the close
  button, Tab wraps inside, the page behind is inert, Escape closes, focus
  returns to the opener. Each move is announced (group label, caption, position)
  by one polite live region.
- Keyboard complete; focus always visible; no focus trap outside a modal.
- Honours `prefers-reduced-motion`: moves are instant, autoplay does not start;
  the lightbox's crossfade becomes a 120 ms fade with no drift (B547).
- Works without JavaScript: the carousel is a scroll snap row in a focusable,
  labelled region (`tabindex="0"`, `role="region"`); tabs are headed
  sections; the accordion is headed sections that the behaviour turns into
  buttons (not `details`, whose `summary` hides the heading from some screen
  readers); the gallery links to the images.
- Right to left pages reverse arrow direction and swipe sense.

**Deferred, not in 1.0:** a tree (nested list) spread, previous and next
pseudo fields and an on page table of contents, which documentation sites
want, are left to a plugin or a later release.

**Carousel looping.** Looping uses clones: the module adds clones of the
first and last slides with `aria-hidden="true"`, moves by buttons,
keys and swipe, and when a move lands on a clone, re-centres on the real slide
on `scrollend` without animation. The visible count is always the real
slide's index plus one. Without a loop, arrows are disabled at the ends.


### Where it is (B478e)

The mechanism and the three core spreads shipped as section 4 describes, with
these paths and differences:

- **Declarations.** `crates/kernel/spreads/<name>.spread.toml`, compiled in
  (`display/spread.rs`, `kernel_spreads!`) and read with
  `deny_unknown_fields`: the keys of the table above, plus `offered` (false
  for `legacy_template`, which the builder never lists). `spread::load`
  takes a list of sources and refuses a name declared twice, naming both
  files; the kernel set is checked at startup (`spread::check_kernel`, from
  `AppState::new`). A plugin's `spreads/` directory is reserved
  (`PLUGIN_SPREADS_DIR`) and not read until B478i. `cell_width` accepted
  `100vw` or `100vw / <integer setting>`, resolved per breakpoint, until
  B478l gave it the grammar above.
- **Stored display.** `QueryDisplay` gains, by addition and flattened into
  the same JSON object, `spread`, `row`, `wrapper` (`title`, `grouping`,
  `summary`, `hide_empty`, `pager`, `show_more_count`), `exposed_sorts` and
  `offset` (`gather/types.rs`, `DisplayLayout`). Each is omitted when unset,
  so a display that names none serializes as before. Every writer writes
  `format` beside `spread` (`spread::format_for`), so the previous release
  draws the same gather in its old format. `format: "unformatted"` reads as
  `list`; the builder saves a posted "Unformatted" as `list` with style
  `plain`. The builder stores a spread only once one, or one of its
  settings, is chosen there, so saving a gather that has only a `format`
  keeps it (and a blog list's theme shape). The new parts are read
  tolerantly: an unknown key is ignored and an unknown value is read as its
  default with a warning, so a display a later release writes never makes
  a gather unreadable after a rollback. A display read to be saved (the
  builder's save) is read strictly instead
  (`QueryDisplay::from_value_strict`), so a value this release cannot read
  is refused there rather than stored as its default. A spread is refused
  on save for rows it does not accept: a `grid`, which draws items, over
  records or a summary.
- **`exposed_sorts` and `offset` are on the display**, not the definition the
  section names: both are about what a page shows, the definition is shared
  by the JSON API, feeds and plugins, and the display already travels with
  every reader that draws. The rows an `offset` skips are rows this viewer
  may see: page `n` starts `offset` rows further into the visible ones
  (`GatherService::execute_definition_after`, `gather/paging.rs`), so a page
  costs its own rows, not the ones before it, and every later page is
  reached. The total counts the rows after the offset.
- **Reading `format`** (`spread::effective`) is as section 4 says, with one
  addition: a `list` of items with no stored spread keeps the theme's
  `post_list` shape (lens, image, year or category groups, the `post-list`
  classes), so every blog listing looks as it did under B478d.
- **Planning.** `display/spread_plan.rs` turns the rows into a `SpreadTree`
  (`plan_spread`): settings read leniently (a bad value logged once and its
  default used, never an error page), the classes the settings produce, the
  grouping sections with their headings, columns with sort links and
  `aria-sort`, the summary, the empty state and the pager. It is pure and
  unit tested. It is a separate tree from `plan_display`'s, which plans one
  item; `display/spread_render.rs` fills it (rows through `listing::render`
  for a lens, or each field through its look for fields rows) and draws it.
  A lens draws each row from the whole item, so a gather drawn through a
  lens is fetched without its field list (`spread::fetched`); its filters,
  sorts and access are unchanged. The first rows lens leads the gather: it
  draws the first rows of page one only.
- **Grouping.** Up to three levels (`MAX_GROUPING_LEVELS`). `order: "rows"`
  orders groups by their first row in the gather's order, which is the
  newest row when the gather sorts newest first; `order: "key"` sorts by the
  key. Month and day keys read `2026-12` and `2026-12-08`. Headings are
  relative: the title sits one below the place the spread is drawn (an
  `h2` under a page's `h1`), the first group level one below the title,
  and each row's own heading one below the deepest group.
- **The wrapper** is `templates/gather/spread.html`: title (with tokens),
  description, exposed form (its "Clear" link is the reset), header,
  summary, the spread or the empty text, the pager and the footer. Header
  and footer go through `filtered_html` after their tokens are filled with
  escaped values. `PagerStyle::Infinite` reads as `load_more`. `show_more`
  draws every fetched row, hides those after the first N with
  `data-more`, and the `show_more` behaviour reveals them and focuses the
  first; without JavaScript every row shows. `load_more` appends the next
  page's rows into the same list or table. `hide_empty` never hides a
  wrapper holding an exposed form, so a visitor who filtered down to
  nothing can widen the filter. A visitor's chosen sort comes first and the
  gather's own sorts follow as tie-breakers, so pages do not repeat rows.
- **The table** takes its default sort from the gather's first sort; it has
  no separate `default_sort` setting. Its caption is always present: the
  `caption` setting, else the title, else the gather's label, visually
  hidden unless `caption_visible`.
- **Grid classes** (`spread-grid--md-cols-3` and the like) are written for
  the stock breakpoint widths in `static/css/spreads/grid.css`; a theme that
  moves its breakpoints moves them in its own stylesheet. The builder checks
  settings against the stock theme tokens.
- **Templates.** A spread draws through `spreads/<name>--<gather id>.html`
  when the theme has it, else the template its declaration names
  (`Spread::template_suggestions`). `templates/spreads/{list,grid,table}.html`,
  under the template lint (`| safe` only on a row's or a cell's plan made html).
  `templates/gather/query.html` no longer prints `content`; the stock
  `query--list.html` and `query--table.html` are gone. A gather's own
  `gather/query--{id}.html`, and a theme's `gather/query--{format}.html` for a
  display that names no spread, still render as before.
- **Tiles and page builder references.** A gather tile reads `spread`, `row`
  and `offset` from its own config (`models::tile::gather_tile_layout`) and
  draws through a spread when its gather stores a spread or a row, is a
  `grid`, or the tile names a spread or row; a gather with only a `list` or
  `table` format keeps the tile's list of linked titles, because a `table`
  chosen for a gather's own page is no sidebar, and a tile with no rows and
  no empty text draws nothing under its title. A table in a tile or a
  reference links its sortable headings to the gather's own page, sorted. Each drawing of a
  gather has its own rows id, so a tile and the gather's page do not share
  one. Both run their
  gather with their row count as the page size, so only the rows shown are
  fetched (`routes::helpers::resolve_gather_reference`). A page builder
  reference gives its template `html` beside `rows`, and the page attaches
  the modules its rows' behaviours need (`RenderedPage::scripts`).
  References take no per reference overrides and are not yet counted in the
  shared traversal budget of section 6.
- **Assets.** Each spread's stylesheets and its behaviours' modules are
  collected per page (tiles included, through `TileAssets`) and printed once
  each by `base.html`, modules as `type="module"`; nothing is inline.
- **Cost.** A grid of 5 or 20 posts through `card`, and a table of 5 or 20,
  run the same statements the same number of times with no plugin calls
  (`performance_test`, `a_grid_and_a_table_cost_the_same_at_5_and_20_rows`).
- **`load_more`** appends the next page's rows and recounts the result
  summary, a polite live region, from the page it loaded.
- **Not yet:** the exposed form placed in a tile; behaviours attached to
  rows `load_more` appends (a trimmed text's toggle in a new row); checking
  `exposed_sorts` fields against the gather and field access when saved (a
  visitor's choice is already limited to the list); page builder references
  in the shared traversal budget, and their own spread or row.

### Where it is (B478f)

The four interactive spreads shipped as section 4 describes, through the
same mechanism as `list`, `grid` and `table`, with these paths and
differences:

- **Declarations.** `crates/kernel/spreads/{carousel,gallery,accordion,tabs}.spread.toml`,
  templates `templates/spreads/<name>.html`, stylesheets
  `static/css/spreads/<name>.css` (tabs also attach `accordion.css`, which
  draws their narrow screen form). All four take item rows through a lens;
  the carousel and gallery default to `card`, the accordion and tabs to
  `summary`.
- **Behaviours, not spread modules.** None of the four declares `module`.
  The plan names the kernel behaviour each needs
  (`spread_plan::spread_behaviour`: carousel `carousel`, gallery
  `lightbox`, accordion `accordion`, tabs `tabs`), and the page attaches it
  as it attaches a look's, once and only where used. So a carousel spread
  and an `image_carousel` look share one script, and the closed set of
  section 2 stays closed. The four modules in `static/js/behaviours/`
  enhance both their look or lens group markup and the spread's; `tabs.js`
  imports its narrow screen accordion from `accordion.js`. `module` stays
  for plugin spreads (B478i).
- **What the plan adds.** `SpreadTree::widget` carries what a template
  reads beyond its settings: the name for screen readers (the `label`
  setting, else the title, else the gather's label), the most slides in
  view at any width (how many slides the loop clones at each end), the
  slides moved by one press, the row heading level of an accordion or tabs
  (their `heading_level` setting, relative to where the rows sit, so the
  row's own lens heading is one below it) and the width in CSS pixels, from
  the theme's breakpoints, below which tabs are an accordion. A row gains
  `label` (the chosen field as plain text, else the title) and, in a
  gallery, `image` (the first image of the chosen field, else of the type's
  first image field), both read from the gather's own row: its fields
  already cut by the field access pass, its files already resolved by the
  gather in one batch. A field the pass removed shows no image whatever
  files arrived beside it. Nothing is loaded and no plugin is called
  (`performance_test`,
  `a_carousel_and_a_gallery_cost_the_same_at_5_and_20_rows`).
- **Carousel.** Settings: `label`, `loop` (on), `arrows` (on), `dots`,
  `count` (on), `per_view` per breakpoint (1 to 4), `per_move`, `effect`
  (`slide` or `fade`; a fade shows one slide at a time), `peek`, `autoplay`
  (off), `interval` and `pause_button`, which a `forces` constraint turns on
  with autoplay. Stopping on hover and focus is always on, not a setting.
  A carousel or tabs is one widget over its page's rows, so its rows are
  never trimmed by the `show_more` pager (its link to every result stays)
  and `load_more` is drawn as the `mini` pager's previous and next links:
  slides appended after the loop's clones, or sections after a tab list
  built once, would sit outside the widget. The accordion takes rows
  loaded in place: `load_more` appends the next page's items into the
  accordion (`data-rows-list`) and announces them (`display:rows-added`),
  and the behaviour gives each a closed button under the one open rule.
  A fade without dots draws its arrows whatever `arrows` says, since it has
  no row a mouse could scroll. Left and Right move it when the track or a
  control has the focus, never from a link inside a slide, which the move
  would carry out of view. Autoplay without `loop` starts again from the
  first slide when it reaches the end.
  The clones are not `inert`: with several slides in view the row often
  rests with a clone in view (at the last real slide, the first slides
  follow it as clones), and an inert card there could not be clicked. A
  clone's links and buttons are out of the tab order (keyboard users reach
  them on the real slide) and a click on one clicks its twin on the real
  slide, so behaviours bound there run.
  Without script it is the scroll snap row: a `section` named for screen
  readers, a track with `tabindex="0"` and `role="group"` ("Slides"), each
  slide a `group` with `aria-roledescription="slide"` named "N of M".
  The track is a `group`, not the `region` the list above names: the
  `section` around it is already the carousel's named region, and a second
  landmark inside it would only repeat it.
  The behaviour adds `aria-roledescription="carousel"`, the rotation button
  first, previous and next, a visible count ("3 of 12", "Slides 4 to 6 of
  12" with several in view) and a visually hidden `aria-live` region
  ("Slide 3 of 12"), off while rotating and polite otherwise (the track's
  `aria-live` follows it); with dots, a `tablist` of dots and slides as
  `tabpanel`s. The loop is the one section 4 describes: clones as many as
  can be in view or moved past at once, `aria-hidden`, and on
  `scrollend` (a short debounce of `scroll` where the event is missing) a
  move without animation from a clone to the same place among the real
  slides. Moves use `scrollTo`, never `scrollBy`: with
  `scroll-snap-stop: always` (one slide a swipe), a relative scroll stops at
  the next slide. When every slide fits in view nothing moves and no clone
  or control shows. Focus entering the carousel, the rotation button included,
  stops rotation until the button is pressed; a pointer press on the
  button is a press, not focus arriving, so the click decides.
- **Gallery.** Settings: `label`, `image_field`, `caption_field`, `columns`
  per breakpoint, `gap`, `aspect_ratio` (1:1), `show_captions` and `loop`.
  Each thumbnail links to the full image; a row without an image is drawn
  through its lens. The lightbox is one native `dialog` per page, shared
  with the image look's lightbox links (`base.css` styles it): close,
  previous, next and the counter, named by the caption or "Image N of M",
  focus on close when it opens, Tab and Shift+Tab wrapped inside, Escape
  closing it, focus back on the thumbnail. The set is read at each opening,
  so rows a `load_more` appends join it.
- **Accordion.** Settings: `heading_field`, `heading_level`, `open` (`many`
  or `one`) and `first_open` (on). Not `details`, as section 4 says: a
  heading over a panel, which the behaviour turns into a button inside the
  heading. With `one`, opening a panel closes the others; the open one can
  still be closed, so no button is ever `aria-disabled`.
- **Tabs.** Settings: `label`, `label_field`, `heading_level`,
  `orientation`, `activation` (manual by default) and `accordion_below`
  (`md` by default, or `none`). Each section stays a heading over its panel
  in the markup; the behaviour builds the tab list at and above the width
  and the accordion below it, and redraws when the width crosses it,
  keeping the shown section and the focus. With manual activation the
  arrows move the tab stop with the focus; focus leaving the tab list gives
  it back to the selected tab, so Tab and Shift+Tab return to the tab whose
  panel is shown.
- **Grouping.** The gallery and the accordion draw group headings as the
  grid does. A carousel and tabs draw their rows in one run, without group
  headings: one row of slides or one tab list has no place for them.
- **Browser checks.** `tests/admin-a11y/specs/spreads.spec.mjs` runs in the
  "Admin accessibility" job over photo stories `scripts/seed-stories.sh`
  writes (called by `seed-site.sh`): each spread by keyboard alone, the
  carousel by touch at 390 pixels (a swipe from the last slide lands on the
  first, and back; where a synthetic touch pans nothing at all, as in
  headless Chromium on Linux, a plain scroller asked first says so and the
  same drag is sent as a scroll gesture), with script refused, with reduced motion and with
  autoplay, the lightbox's focus trap, and axe on each page.
  `tests/admin-a11y/b478f-spreads.mjs` takes the screenshots in
  `docs/screenshots/b478f/`.
- **Not yet:** a carousel or tabs whose rows a `load_more` or `show_more`
  pager changes after the page is drawn (the carousel counts the slides it
  found). A gallery's thumbnails draw through the `thumbnail` image set
  since B478h (section 5, "Where it is (B478h)").

### Where it is (B547)

Three display follow ups the AgriturismoPuro demo found (a holiday house:
one heading per room, the photos under each, a page of places to visit):
`docs/BACKLOG.md`, BL-176 to BL-178.

- **The page wide lightbox.** The `gallery` spread and the `image` look
  (with `link` set to `lightbox`) gain `sequence`: `self`, the default, is
  the behaviour before (a gallery steps through its own images, an image
  look's link shows its one image), and `page` makes every lightbox image
  on the page whose sequence is `page` one sequence, in document order,
  looping both ways, counted across the page ("8 of 21"). It is read at
  each opening, so rows a `load_more` appended join it; a carousel's clones
  (`data-clone`) are left out, their real slides counted once. Keys,
  buttons and the swipe are the module's as before; there is still one
  `lightbox.js` and one `dialog` per page.
- **Group label and caption.** `group_label` is `none` or `group`. With
  `group`, the dialog shows above the caption the `data-lightbox-group` of
  the nearest element around the link that carries one, each written by
  the kernel from the plan, never read from headings on the page: a
  gallery's group list (its innermost gather group heading, the `grid` and
  `list` spreads' too), a lens group (`draw.rs`, the group's label), and
  the gallery itself (its name for screen readers, else the gather's
  title). The caption is the `caption_field` as before (an image look's is
  carried as `data-caption`). With neither the dialog shows the image's alt
  text. Both lines and the position are announced on each move by one
  polite live region (`.lightbox__status`); the dialog is labelled by the
  caption element, else "Image N of M".
- **Motion.** A move is a crossfade of 240 ms, ease out, the incoming image
  drifting 32 px in from the side it comes from and the outgoing one 32 px
  out the other way, mirrored on a right to left page. With
  `prefers-reduced-motion: reduce` it is a 120 ms opacity fade with no
  drift (above the page wide reduced motion rule in `base.css`, which would
  otherwise make it 10 ms). A new move removes the image still leaving and
  fades out the one arriving from where it is, so presses never queue.
- **Loading.** The image box is a fixed stage (72 percent of the window's
  height, at most 900 px; 62 percent below 768 px) the image is fitted
  into. The dialog first shows what the link already shows: the full file
  when it is decoded, else the thumbnail when it has loaded, else the full
  file. When the full file has decoded (`img.decode()` on a separate image)
  it replaces the thumbnail in place, with no change in the box's size. The
  next and previous full files are fetched and decoded ahead; the last
  few decoded stay ready, and a load for an image no longer shown or next
  to it is stopped. A move started while another runs begins from the frame
  on screen, so the stage never shows its background between images. The
  thumbnail is the image style's derivative when the image look names a
  style and the site serves styles, and the full file otherwise (then the
  swap changes nothing); the browser check serves a full file of its own
  size to prove the swap. The carousel shares no code with the lightbox
  and is unchanged.
- **Open in maps.** The look `open_in_maps` (`looks/open_in_maps.look.toml`,
  values in `display/maps.rs`, template `looks/open_in_maps.html`) reads a
  point as the kernel stores one. The kernel has no core coordinate type:
  a point is a plugin field kind's value with `lat` and `lon` parts (and a
  `label` part), the shape the `geo.geocode` slot's callers write
  (`plugins/trovato_field_kind_ref`, `plugins/test_geo_caller`). The look
  also takes a Float field holding a latitude, with `longitude_field`
  naming the Float field beside it (or `latitude_field` and
  `longitude_field` both set, on any Float field; a named `latitude_field`
  that is empty, hidden from the viewer or not a number means no place,
  and the look draws nothing). The button shows the
  place name (`label_field`, else the point's own `label`, else the item's
  title) or, with `button` set to `number`, the value of `number_field` (a
  pin number), the name then read by screen readers after it. Each link is
  a setting: Apple Maps and Google Maps on, OpenStreetMap off. The Apple
  and Google links carry the destination's coordinates and driving mode,
  and the start when `origin_latitude` and `origin_longitude` are set:
  `https://maps.apple.com/directions?source=<olat>,<olon>&destination=<lat>,<lon>&mode=driving`
  (Apple's unified Maps URLs, `/directions` with `source`, `destination`
  and `mode`, checked on 2026-12-20 against
  <https://developer.apple.com/documentation/mapkit/unified-map-urls>) and
  `https://www.google.com/maps/dir/?api=1&origin=<olat>,<olon>&destination=<lat>,<lon>&travelmode=driving`.
  Without a start the Apple link has no `source`, and web Apple Maps asks
  the visitor where to start; Google leaves `origin` out and starts from
  the visitor's place. OpenStreetMap, when on, is a driving route from the
  start (`/directions` with `engine=fossgis_osrm_car`), or without a start
  the place marked on its map, with no route and no mode. The start is set
  per look (in a lens configuration, so once per item type and lens), not
  site wide. Coordinates are written
  to at most six decimals. A value with no point in range draws nothing.
- **The menu, with and without script.** The markup is a `details` with a
  `summary` (the disclosure button) and a list of plain links, so without
  script it opens and closes and its links navigate. The behaviour
  `open_in_maps` (`static/js/behaviours/open-in-maps.js`, delegated from the
  document) adds Down and Up from the button into the links, Down, Up, Home
  and End between them, Escape closing the menu and returning focus to its
  button, a click outside closing it, focus leaving by Tab closing it, and
  one menu open at a time. Taps navigate everywhere: the outside handler
  listens for `click`, never `pointerdown` or `touchstart`, ignores every
  event whose target is inside a menu, and nothing calls `preventDefault`
  or `stopPropagation` on a link's activation; menus close on `pagehide`.
  The links are navigations, so no page loads anything from another
  origin.
- **Reusing the menu in a map spread plugin.** A map plugin's pin popup
  draws the same markup: a `details` with `data-behaviour="open_in_maps"`
  and the `look-maps` classes, holding a `summary class="look-maps__button"`
  and a `ul class="look-maps__links"` of `a class="look-maps__link"` plain
  anchors, the addresses built as above. The plugin names the kernel
  behaviour `open_in_maps` (section 8: plugins use kernel behaviours), and
  because the module is delegated from the document, a popup created after
  the page loaded works with no further call. A popup library that
  swallows clicks must let link activations through: Leaflet's popup does
  swallow them unless its content is excluded from the map's click
  handling with `L.DomEvent.disableClickPropagation(content)` (and
  `L.DomEvent.disableScrollPropagation`), and the plugin must not call
  `preventDefault` on a click inside the popup. Stopping propagation at the
  popup is fine: the module never needs a click from inside a menu. The
  kernel's own `map` behaviour (B627, "Maps" below) does exactly this, so
  a plugin that only needs a map of places writes the map markup instead.
- **Browser checks.** `tests/admin-a11y/specs/b547.spec.mjs` over the house
  `scripts/seed-b547.sh` writes (21 photos of three rooms in two gallery
  spreads, a `self` gallery, six places), in Chromium (`light`) and WebKit
  (`webkit`, `npm run test:webkit`), at 390 and 1440 pixels: the sequence
  across spreads and its loop, `self`, the timings and transforms of a
  move with and without reduced motion, five rapid presses, the delayed
  full file, the maps links with and without script and by keyboard, a tap
  on a link standalone and inside a container that stops events as a map
  popup does, and the sticky bar, with axe on each page.
  `performance_test`
  (`page_wide_lightbox_galleries_and_a_maps_list_cost_the_same_at_5_and_20_rows`)
  holds three `page` galleries and a maps list to the same statements and
  no plugin call at 5 and 20 rows.

### Maps (B627)

The kernel draws a movable, zoomable map of one or more places, through the
`map` look on an item's place fields and from markup a plugin's page writes.
Leaflet 1.9.4 draws it, served from the site (`static/vendor/leaflet/`, its
files, licence and hashes in `SOURCE.md`), over tiles from one tile server
the operator names. Only a page that has a map may load tiles, and that holds
when the page comes from the page cache.

**The tile server.** Three settings, read once at start
([docs/deployment/maps.md](../deployment/maps.md), and `.env.example`):

| Setting | Default | Meaning |
|---|---|---|
| `MAP_TILE_URL` | `https://tile.openstreetmap.org/{z}/{x}/{y}.png` | The tile address. Empty turns maps off for the install. Anything but an `https` address holding `{z}`, `{x}` and `{y}` (and no other placeholder, space, quote or `;`) stops startup with a message naming the setting. |
| `MAP_TILE_ATTRIBUTION` | `© OpenStreetMap contributors` | The words every map shows in its corner, plain text, one line. Required when `MAP_TILE_URL` names another server. |
| `MAP_TILE_ATTRIBUTION_URL` | `https://www.openstreetmap.org/copyright` with the default server, else none | Where the attribution links. |

The tile address's origin (`https://host[:port]`) is the one source a map
page's policy gains, in `img-src` only (`middleware::security_headers`,
`MapPolicy`). The visitor's browser asks the tile server for tiles directly;
what that sends is in
[privacy-and-consent.md](privacy-and-consent.md), "Maps and the tile server".

**The markup contract.** What the `map` look writes (`templates/looks/map.html`)
and what a plugin's page may write; every value escaped by whoever writes it:

```html
<div class="map map--medium" data-behaviour="map" role="region"
     aria-label="Map: places to visit" data-zoom="15"
     data-label-zoom-in="Zoom in" data-label-zoom-out="Zoom out"
     data-label-close="Close"
     data-label-tiles-failed="The map's background could not be loaded. …">
  <ul class="map__places">                 <!-- an ol when the places are numbered -->
    <li class="map__place" data-lat="43.4677" data-lon="11.0432" data-number="1">
      <span class="map__name">Mercato &amp; Duomo</span>
      <details class="look-maps" data-behaviour="open_in_maps">…</details>
    </li>
  </ul>
</div>
```

- The region's `aria-label` is the map's name for screen readers.
- Each place is a `.map__place` with `data-lat` and `data-lon` (degrees, in
  range; a place out of range is left off the map), its name in
  `.map__name`, an optional `data-number` the marker shows, and optionally
  the place's "open in maps" menu, the markup of "Open in maps" above
  (`templates/looks/_maps_menu.html`, which both looks include).
- `data-zoom` is the zoom a map of one place opens at (1 to 19, 15 by
  default, a street), unless the place has a route to show whole. A map of several places opens showing them all.
- `map--small`, `map--medium` and `map--large` set the height. No `style`
  attribute is needed or allowed.
- The words are the `data-label-*` attributes, written from the locale
  strings by the look; a plugin may leave them out, and the module then
  reads the same words from the page's translated table
  (`templates/script-text.html`).
- The markup carries no tile address. The kernel writes the install's in a
  `template[data-trovato-map-tiles]` on a page with a map, and the module
  reads only that, so a plugin cannot name another server (and the policy
  would refuse its images if it tried).
- Later parts extend it by addition: a list of results beside a map and
  "Show on map" (B628, "A list with its map" below) and a start and routes
  (B629, "Driving routes" below) are new attributes and children, and a
  module that knows none of them draws what is described here.

**The behaviour.** `map` joins the closed set
(`crates/kernel/src/display/behaviour.rs`, `static/js/behaviours/map.js`)
and brings `open_in_maps` with it for its popups. The module waits until the
map comes within 300 px of the window, then loads Leaflet, draws the map and
hides the list:

- It opens on all its places (`fitBounds`), or on one place at `data-zoom`;
  with routes, on those and the start too ("Driving routes" below).
- Zoom buttons, double click, pinch and the keyboard move it (Tab to the
  map, then the arrow keys, `+` and `-`). The mouse wheel scrolls the page
  and does not zoom (`scrollWheelZoom: false`); over a card too tall for the
  map it scrolls the card first.
- The attribution is always shown, inside the map at every width.
- A marker is a `button` named for its place (its number shown when it has
  one). It opens a popup, the place's card, holding the place's menu, a copy
  of the list's made when the popup first opens, open, with the same links.
  With the menu open the popup is measured again: no taller than the map (it
  scrolls inside when it must) and moved into view. The popup's content is excluded from Leaflet's
  click and scroll handling (`L.DomEvent.disableClickPropagation` and
  `disableScrollPropagation`) and nothing calls `preventDefault` on a click
  in it, so its links navigate. Escape in the popup closes it and puts focus
  back on the marker; a popup opened from the keyboard takes focus.
- **Pointing** (`drawPopups`). A mouse that rests on a marker for 100 ms opens
  the card a click opens, and the card closes 300 ms after the mouse has left
  both, so a visitor can move into it and use its links. One card shows at a
  time: another marker's replaces it. A click, a tap or Enter on the marker
  keeps the card until it is closed with its button, Escape, a click elsewhere
  on the map or a second click; keyboard focus moved into a card keeps it too.
  While one is kept, a marker pointed at shows its own, and the kept one is
  back once the mouse leaves, with keyboard focus where it was in it; until
  then focus waits on its marker. Escape closes a card without the mouse moving,
  and it opens again only after the mouse has left the marker. A card opened by
  pointing never takes focus, and touch opens nothing by pointing.
- **Room for a card.** The map moves no further than it takes to have the whole
  card inside it. The margin kept at the edge gives way before a route that is
  wholly on show does (`moveFor`). What then lies under a mouse at rest was not
  pointed at: it opens nothing until the mouse has moved 24 pixels away. The
  mouse leaving the card and its marker closes the card within that too.
- With reduced motion asked for, nothing animates: zooms, pans (the
  keyboard's and a popup's, which Leaflet would animate) and the glide after
  a drag.
- Maps in rows a pager appends in place (`load-more.js`,
  `display:rows-added`) are watched as the page's first ones are; they draw
  when the page attached the map module and the tile server, as the first
  page of a gather drawing the look has.
- When a tile fails the map says so once, under the map; markers, popups
  and links keep working.
- Without script, with maps switched off (the module is then not attached),
  or when Leaflet cannot load, the list is the page: each place's name and
  its menu of links. There is never an empty box.

**What a page with a map attaches.** The map module, `open-in-maps.js`,
Leaflet's stylesheet and the tile server, each once, through
`routes::helpers::merge_page_assets`, the one way a page attaches an asset.
That call records that the page has a map; `middleware::edge_cache` turns
the record into the `MapPolicy` response extension, the page cache stores it
with the entry (`cache::page::Entry::map`; an entry stored before reads as no
map) and restores it on a hit (its key carries a digest of the tile settings,
`display::map::cache_version`, so a page written under other settings is
never served), and `middleware::security_headers` adds the
tile origin to `img-src` on a success only, beside the frame exception when
both apply, keeping report only mode and the report address. An error page
that replaced a map page's body, and a `304`, get the plain policy. Leaflet's
own script is loaded by the module from the site; the map's rules, with and
without script, are in `static/css/base.css`, and those of a list with its
map in `static/css/spreads/map.css`. The start's and the routes' are in
`static/css/map.css`, attached with Leaflet's, so a page without a map does not
load them. A page without a map gains no
source, script or stylesheet.

The canvas is its own stacking context (`isolation: isolate` on `.map__canvas`),
so the numbers Leaflet gives its layers and controls, up to 1000, stay inside
the map, and a theme's menu or the sticky bar opened over it is drawn above it
whatever its own number (`tests/admin-a11y/specs/bg30w.spec.mjs`).

**Plugin pages.** A themed page a plugin answers with
(`routes::plugin_api`, `themed_response`) gets every kernel behaviour its
markup names in a `data-behaviour` attribute (`behaviour::named_in`), not
only `map`: each module once, as a lens's are. No plugin call is added: the
markup is read in the kernel, by an HTML tokenizer (`lol_html`), so a
comment, a script's text, a template's inert content or words inside
another attribute name nothing. A plugin's admin page (`page--admin.html`)
attaches no behaviours and gains no tile server, as before, so a map there
stays its list. A plugin
names no tile server; it has none to name.

**The look.** `map` (`looks/map.look.toml`, values in `display/map.rs`)
takes the place values `open_in_maps` takes: a plugin kind's `lat` and `lon`
parts (every value a field holds, each a place, named by its `label` part)
or a Float latitude beside a Float longitude, with `latitude_field`,
`longitude_field` and `label_field` as there. Its own settings:

| Setting | Default | Meaning |
|---|---|---|
| `height` | `medium` | `small`, `medium` or `large`. |
| `zoom` | 15 | The zoom a map of one place opens at, 1 to 19; not used when the place has a route. |
| `menu` | on | Whether each place's popup and the list carry the map apps menu. |
| `numbered` | off | The markers show 1, 2, 3 in the field's order, and the list is an `ol`. |

`apple`, `google`, `openstreetmap` and the directions start
(`origin_latitude`, `origin_longitude`, `origin_label`) build the menu's
links exactly as in "Open in maps", and mark the start on the map. The
settings of "Driving routes" below add the drive from there.

**Checks.** `crates/kernel/tests/map_test.rs`: the policy with and without a
map on a rendered item page, a page cache hit, a plugin's page with and
without the markup (and with text that only looks like it), a plugin's admin
page, an error page, maps off, a cached map page after the tile settings
change, and a place name with markup and quotes; unit tests in `security_headers` (a `304`, report only, the frame
exception), `display::map` (bad settings, Leaflet's hashes),
`display::behaviour`, `routes::helpers` and the look catalogue.
`tests/admin-a11y/specs/b627.spec.mjs` in Chromium (and WebKit with `npm run
test:webkit`) at 390 and 1440 pixels, the tile server answered by the test:
markers, the popup and its links, the keyboard, no script and refused tiles,
with axe on each page; and a map below the window that loads nothing until
scrolled near, a small map's popup, a map in appended rows and reduced
motion. Every request to another origin is answered or refused by the test.
`tests/admin-a11y/specs/b666.spec.mjs`, the same way: a card opened by
pointing, kept by a click, closed by Escape, at the map's edge, by touch and by
keyboard; `static/js/test/map-card.test.js` holds how far the map moves.
`docs/images/b666/` shows it with real tiles. `performance_test`
(`a_page_of_maps_costs_the_same_at_5_and_20_places`) holds a page of 5 and 20
maps to the same statements and plugin calls.

### A list with its map (B628)

A list of places beside a map of them: each card and its pin carry the same
number, "Show on map" on a card selects its pin, choosing a pin selects its
card, and each card offers directions. The `map` spread
(`spreads/map.spread.toml`, `templates/spreads/map.html`) draws it from any
gather of items, and a plugin's page may write the same markup. Both use the
one map module of "Maps" above.

**The settings.** A site builder picks Map under Spread in the gather builder
and the lens each card is drawn through under Each row (`card` when none is
chosen).

| Setting | Default | Meaning |
|---|---|---|
| `place_field` | none | The values the `map` look takes: a plugin kind's point, or a Float latitude. |
| `longitude_field`, `latitude_field`, `label_field` | none | As in the `map` look. |
| `side` | `end` | Where the map is on a wide screen: `end`, after the list, or `start`, before it. |
| `height` | `large` | `small`, `medium` or `large`; never more than half the window's height on a narrow screen, nor more than fits in the window beside a list. |
| `numbered` | on | Whether cards and pins show numbers. |
| `menu` | on | Whether each card has the directions menu. |

`apple`, `google`, `openstreetmap` and the directions start
(`origin_latitude`, `origin_longitude`, `origin_label`) are as in "Open in
maps", and mark the start on the map; "Driving routes" below adds the drive
from there.

- **Groups.** A grouped gather draws a list and a map for each group, the map
  named for its group and numbered from 1. In one list without groups the
  numbers run on through the pages; a list paged by cursor, which cannot
  know how many rows came before, starts each page from 1, and `load_more`
  numbers what it adds on from the last card.
- **A row without a place** keeps its card and number and has no pin, no
  "Show on map" and no directions. A place the viewer may not see is the same
  thing: the gather's field access pass has already taken the value out of
  the row (`display::spread_render::place_rows`), so nothing of it is in the
  page. A field that holds several places gives the row its first.
- **Cost.** A place is read from the gather's own row: no statement and no
  plugin call per row (`performance_test`,
  `a_list_with_its_map_costs_the_same_at_5_and_20_rows`). A page with no
  place on it, and no later page to load in place, attaches neither the map
  module nor the tile server.

**The markup contract, extended.** A complete plugin page body; every value
is escaped by whoever writes it:

```html
<div class="map-lists">
  <div class="map-list" data-map-list>
    <div class="map map--large map-list__map" data-behaviour="map" role="region"
         aria-label="Map: places to visit" hidden></div>
    <ol class="map-list__cards" role="list">
      <li class="map-list__card" data-map-card data-number="1"
          data-name="Torre Grossa" data-lat="43.46772" data-lon="11.0429">
        <span class="map-list__number">1</span>
        <div class="map-list__body">
          <h2>Torre Grossa</h2>
          <div class="map-list__actions">
            <button type="button" class="map-list__show" data-map-show hidden>Show on map<span
              class="visually-hidden">: Torre Grossa</span></button>
            <details class="look-maps" data-behaviour="open_in_maps">
              <summary class="look-maps__button"><span class="look-maps__label">Directions</span><span
                class="visually-hidden">: Torre Grossa</span></summary>
              <div class="look-maps__menu"><ul class="look-maps__links">
                <li><a class="look-maps__link" rel="noopener"
                  href="https://www.google.com/maps/dir/?api=1&amp;destination=43.46772,11.0429&amp;travelmode=driving">Google
                  Maps<span class="visually-hidden">: Torre Grossa</span></a></li>
              </ul></div>
            </details>
          </div>
        </div>
      </li>
      <li class="map-list__card" data-map-card data-number="2">
        <span class="map-list__number">2</span>
        <div class="map-list__body"><h2>A walk without an address</h2></div>
      </li>
    </ol>
  </div>
</div>
```

- `data-map-list` ties one map to the `data-map-card` elements inside the
  same element. No ids are needed, and a page may hold several. The classes
  give the layout and the marking, from `static/css/spreads/map.css`, which
  the kernel attaches to a page whose markup holds `data-map-list`; the
  module reads only the attributes.
- A card with `data-lat` and `data-lon` in range has a pin; `data-name` names
  it and `data-number`, when there is one, is what it shows. The kernel
  computes nothing for a plugin: it writes the same number in both places.
- The map and each `data-map-show` button carry `hidden`; the module shows
  them when there is a tile server and a place to draw. Without script, or
  with maps switched off, the page is the list and its links, and nothing
  claims a map.
- A map inside a `data-map-card` (a card whose own lens draws the `map` look)
  is an ordinary map of its own places.
- The words the module needs (`data-label-selected` with `{name}` in it, and
  those of "Maps") may be written on the map; left out, they come from the
  page's translated table.

`test_plugin_api`'s page `/tpa/map?cards` is this example with four places.

**Selection.** One place of each map is selected at a time, the first when
the page opens. Its card and its pin have `aria-current="true"`; a line under
the map, a polite live region, names it ("Selected: 3. Torre Grossa"). "Show
on map" centres the pin (a place with a route shows the route instead) and
scrolls the map into view only when it is not. Choosing a pin scrolls its card
into view, except where the list is under the map and the place has a route,
which that would scroll away, and leaves focus on the pin; a pin
here opens no popup, since its card has the menu. The selected card has a
thick edge and a squared, filled number, and the selected pin is larger and
ringed, so neither is told apart by colour alone.

**Close pins.** Pins that would overlap are drawn just far enough apart to
tap (`separate` in `map.js`): the selected one always on its place, each other
at the nearest point to its own that is free, worked out again after each zoom
and selection. A pin is a 32 pixel circle, the selected one 44, and no two
overlap whatever the number of places on one point. While a zoom is animating
the pins move together with the map and settle when it ends.

**Layout.** The columns follow the width the list has (a container query, 44
`rem`), not the window's, so a list in a narrow region stacks. Beside its list
the map is sticky inside the list's own grid: it stays in view while that list
scrolls and stops at its end, under the sticky bar when it shows
(`--layout-gap-top`, set by `sticky-bar.js`). Stacked, the map is above its
list.

**Paging.** With `load_more` a later page's rows join the list of their own
group (`data-rows-section`, `data-group`), wherever it is on the page, and are
numbered on from its last card; a new group is added with a list and a map of
its own. The map gains their pins (`display:rows-added`) and zooms out when one
is outside its view; the selection stays. Rows `show_more` reveals gain their
pins the same way (`display:rows-shown`).

**Checks.** `crates/kernel/tests/map_spread_test.rs` (numbers with and without
groups, a place the viewer may not see, no place, a later page, the settings),
`map_test.rs` (the plugin's page), `static/js/test/map-separate.test.js` and
`load-more-sections.test.js`, and `tests/admin-a11y/specs/b628.spec.mjs` in
Chromium and WebKit at 390 and 1440 pixels with the tile server answered by
the test: both directions of selection, two places 20 metres apart, the
selected pin on its place at each zoom, load more, show more, the map beside
its own list only, a list with no place, Leaflet refused, the plugin's page
and no script. `docs/screenshots/b628/` holds the pages with real tiles.

### Driving routes (B629)

A map may have a start, and a place a stored driving route from it. Pointing at
the place, focusing it or tapping it draws the route as one line and says its
time. It works on every map above: the `map` look, the `map` spread and the
markup a plugin's page writes. The site stores the route; neither the server
nor the browser asks a routing service for one, and showing one fetches
nothing.

**The settings.** The start is the directions start of the look and the spread
(`origin_latitude`, `origin_longitude`, `origin_label`): the map marks it with
a square pin named for screen readers ("Start: The house"), and the
directions menus start there. Both have three more settings:

| Setting | Default | Meaning |
|---|---|---|
| `route_field` | none | A text field holding the route, a GeoJSON `LineString` from the start to the place. GeoJSON writes each point longitude first. |
| `route_minutes_field` | none | A number field holding the driving time in minutes. |
| `route_distance_field` | none | A number field holding the distance in kilometres, said after the time. |

- **What is checked** (`display/route.rs`): the type is `LineString`, there are
  2 to 2,000 points and every point is in range. Latitude and longitude swapped
  is refused when it puts a point out of range. A route that fails is left out
  and logged once with the item's id and the reason; the place, its pin and
  its time still show. The page carries each point to six decimals and no
  heights. Stored text over 256 KB is refused unread, and a distance that is
  not above zero and at most 20,000 km is not said.
- **What needs what.** The minutes are the drive: a route without them is not
  drawn, and minutes without a route are said as text and draw nothing. Zero,
  a negative number and more than a week are no time.
- **Who sees it.** A route, time or distance in a field the viewer may not see
  never reaches the page, as with the place itself.
- **Several places.** An item has one route, so a `map` look drawing several
  places of one field draws none; in the spread the route goes with the row's
  pin.
- **Cost.** All of it is read from the row or item already loaded: no
  statement and no plugin call (`performance_test`,
  `a_list_with_driving_routes_costs_the_same_at_5_and_20_rows`). A route of
  2,000 points adds about 40 KB to the page before compression; a few hundred
  points draw a road well.

**The markup contract, extended.** The start is on the map's element and the
route on the place's, a `.map__place` or a `data-map-card`. A complete map of
one place with its route, every value escaped by whoever writes it:

```html
<div class="map map--medium" data-behaviour="map" role="region"
     aria-label="Map: a day out"
     data-origin-latitude="43.4703" data-origin-longitude="11.0436"
     data-origin-label="The house">
  <ul class="map__places">
    <li class="map__place" data-lat="43.4022" data-lon="10.8609"
        data-route="{&quot;type&quot;:&quot;LineString&quot;,&quot;coordinates&quot;:[[11.0436,43.4703],[10.99,43.42],[10.92,43.41],[10.8609,43.4022]]}"
        data-route-minutes="45" data-route-distance="31">
      <span class="map__name">Volterra</span>
      <span class="map__time">About 45 min by car, 31 km</span>
      <details class="look-maps" data-behaviour="open_in_maps">
        <summary class="look-maps__button"><span class="look-maps__label">Volterra</span></summary>
        <div class="look-maps__menu"><ul class="look-maps__links">
          <li><a class="look-maps__link" rel="noopener"
            href="https://www.google.com/maps/dir/?api=1&amp;origin=43.4703,11.0436&amp;destination=43.4022,10.8609&amp;travelmode=driving">Google
            Maps</a></li>
        </ul></div>
      </details>
    </li>
  </ul>
</div>
```

The route's data, before escaping, is what a site stores in the text field too:

```json
{"type":"LineString","coordinates":[[11.0436,43.4703],[10.99,43.42],[10.92,43.41],[10.8609,43.4022]]}
```

- `data-origin-latitude` and `data-origin-longitude` are both needed for a
  start; `data-origin-label` is optional. The kernel builds no links for a
  plugin: it writes the same start into its directions.
- `data-route` and `data-route-minutes` are both needed for a route;
  `data-route-distance`, in kilometres, is optional. The module makes the
  checks above again and draws no route that fails one.
- The time in words is the page's to write, so it is there without script. The
  popup of a plain map's place repeats it from `.map__time`, and the module
  says the same words over the map, from the minutes and the page's
  translated table: "About 45 min by car", "About 1 h 10 min by car, 62 km".

`test_plugin_api`'s pages `/tpa/map?routes` and `/tpa/map?cards&routes` write
this for a map of places and for cards tied to a map.

**Showing it** (`showRoutes` in `map.js`):

- **Pointing or focusing.** A pin, the card of a list's place and the popup of
  a plain map's place all stand for the place. The route shown is that of the
  one pointed at or focused, whichever came last; leaving hides it, and so
  does Escape. On a plain map pointing opens the pin's popup ("Maps" above),
  and the route is that of the open popup: it comes and goes with it.
- **Tapping.** A tap on a pin or a card (not on a link or button in it) shows
  the route; a second tap there, or a tap elsewhere on the map, hides it. On a
  plain map it goes with the popup the tap opens. On a list's map the tap
  selects the place too; a tap on a card does not scroll the page to the map.
- **Selecting.** On a list's map, a pin clicked or "Show on map" keeps the
  place's route as the one shown while nothing is pointed at; on a plain map
  a pin clicked does while its popup is open. Pointing at
  another place still shows that one's. The first place, selected when the
  page opens, shows none until the visitor asks.
- **Tap or mouse** is read at `pointerdown`: WebKit reports the click that
  follows a tap as a mouse's.
- **The map** opens showing its places, the start and every route when a place
  has one, and as before when none has. It moves for a route only when part
  of it would lie outside. When it moves under a resting pointer, what then
  lies under the pointer counts only once the pointer leaves that spot.
- **The line** is dark blue over a wider white one, readable on any tile, in
  the pane below the pins. It draws itself in over half a second; with reduced
  motion asked for it is there at once.
- **The label** is a polite live region in the map's corner. While the place's
  own popup is open, which says the time, only screen readers get the label.
  Such a popup is kept low enough that its pin, where the route ends, stays in
  sight below it; its links scroll inside when the map is short.

**Checks.** `display::route` (each reason a route is refused, the time, the
log), `map_spread_test.rs` (the card's data and time, a bad route, fields the
viewer may not see), `map_test.rs` (the look in English and Italian, a hidden
route), `static/js/test/map-route.test.js`, and
`tests/admin-a11y/specs/b629.spec.mjs` in Chromium and WebKit at 390 and 1440
pixels with the tile server answered by the test: hover, focus, tap, second
tap, a click followed by pointing at another place, the map's move, reduced
motion and no script, with axe on each page. `docs/screenshots/b629/` holds the
pages with real tiles and real roads.

### Where it is (B478l)

- **`display/cell_width.rs`** holds the grammar (`CellWidth`, `Fraction`), the
  region (`ContentRegion`) and what an image is drawn with (`CellSizes`, in
  `Context::image_sizes`, narrowed by `Layout::column` for each region of a
  lens layout). `spread::stored_cell_width` reads a stored value:
  the old `100vw` and `100vw / <setting>` read as `1/1` and `1/<setting>`, and
  anything else as the whole content width, with one warning in the log naming
  the gather. The next save of the gather writes the grammar. No released
  builder wrote the key on a gather, so only a display written by hand or by a
  configuration import holds one.
- **`theme/page_layout.rs`** reads `[page_layout]` from `theme.toml`
  ([themes.md](themes.md), "The page's widths"). A theme that declares none is
  measured by the viewport, and so are the front page, item pages and page
  builder references, whose layouts the kernel does not know. A sidebar counts
  only when a tile in it drew something, so its tiles are drawn before the
  gather (`services::tile::draw_first`) and handed on to the page, which reads
  and draws each once as before. A tile that needs the page's own content or
  the AI switch (a section menu, a docs display, a chat) cannot be drawn yet
  and does not count: a sidebar with nothing else is taken for empty, and the
  content for wider than it is. A sidebar that wraps under the content when
  the other one is there says so with `from_alone`.
- **`gather/page_size.rs`** decides what is offered, what a request's
  `per_page` means and what the pager carries. A display that offers sizes gets
  a `full` pager when it had none or `show_more`, because a pager must reach
  the rest. The cap holds for the gather's own size too, and is the engine's
  largest page while a visitor chooses. Tiles, feeds and the JSON API ignore the parameter. A gather whose own
  exposed filter is called `per_page` offers none: the builder refuses the
  pair, and an imported one keeps the filter.
- **Empty texts.** Only a visitor's own filter counts: a value from the
  address's path (a topic page's topic) is what the page is about, and a value
  the engine reads as none (an empty text, `null`, an empty list) is no filter.
  A gather
  with no `no_matches_text` says "Nothing matches your filters." when a filter
  emptied it, where it used to say its `empty_text`. A theme's own gather
  template gets `filtered` and `empty_html`, which the stock blog listing's
  prints beside the exposed form.
- **Link names.** `read_more` already carried the item's title as hidden text;
  `text_linked` does now, and a gather tile's "More" link names its tile. A
  card's one link is its title's, whether the `title` look draws it or a title
  drawn through `text_linked` does, as in the `compact` lens.
- **Tile titles** are `h2` by default and `h3`, `h4` or no title by the tile's
  `title_heading`. What is drawn in the tile starts one level under the title,
  or at `h2` under the page's own heading when it shows none. Themes style
  `.tile__title`, never the element.
- **The builder** has a "Whole card is a link" box, the no matches text and
  the page sizes; `cell_width` and `translations` are written by configuration
  import only. An import is not checked against the grammar, so a value it
  brings in is read as any stored one is.

---

## 5. Image sets

An image set is a named list of widths (say 320, 640, 960, 1280, 1920) and
formats (`avif`, `webp`, and the original's), with a ratio (`original` or an
`aspect_ratio` token) and a fit (`scale`, or `crop` to the ratio around the
file's focal point, a file field B478h adds, or its centre when it has none). Each width, format and ratio
is an image style the kernel synthesises in memory, as it already does for
`w<width>` styles (`image_style::resolve`,
`crates/kernel/src/services/image_style.rs`), so nothing writes to the
`trovato_image_styles` plugin's table and the access check, the derivative
store and the route stay as they are. Sets are stored and edited by that
plugin, in the admin screen it gains. The core sets are `card`, `hero`,
`thumbnail` and `content`; a lens or look naming a set that does not exist
uses `content`.

**Without the image styles plugin** the `image` look draws the original file
alone, with `width`, `height`, `alt` and the loading rules below, and no
`srcset`. Every lens and spread still works.

The `image` look emits:

```html
<picture>
  <source type="image/avif" srcset="... 320w, ... 640w" sizes="...">
  <source type="image/webp" srcset="..." sizes="...">
  <img src="..." srcset="..." sizes="..." width="..." height="..." alt="..."
       loading="lazy" decoding="async">
</picture>
```

- `sizes` comes from the enclosing spread's `cell_width`, a part of the
  content region at each breakpoint, and the lens layout's column (section 4,
  "The width of a cell"); an item page uses the content width.
- `width` and `height` are the file's stored dimensions scaled to the set's
  ratio, so the page does not shift.
- Loading is lazy, except the first image of the first spread on a page and
  every `hero` image, which are eager with `fetchpriority="high"`.

Plan item B478h also fixes the four image style bugs: derivative URLs name
the format and a short hash of the style's effects in the style segment
(`/files/styles/<set>_<width>_<format>_<hash>/<path>`), so the route finds the
original; the content type comes from the format the derivative was written
in; the derivative is stored under that same versioned name, so an edited
style makes new files at new URLs, which the image look emits from then on.
Derivatives are served with a one year public lifetime
(`PUBLIC_MAX_AGE`, `crates/kernel/src/routes/image_style.rs:21`), so the
version in the URL, not revalidation, is what makes a browser or a CDN fetch
the new bytes; a request for an old hash answers with a redirect to the
current one, and cron removes the old files. The admin screen is built.

### Where it is (B478h)

Image sets and the four image style fixes shipped as this section describes,
with these paths and differences:

- **Sets.** `trovato_image_styles` stores them in its `image_set` table
  (`migrations/003_create_image_set.sql`: name, label, widths, formats in
  preference order, a fallback width, a ratio and a fit), exported and
  imported with `image_style` through the manifest's `[config] tables`. The
  seeds (`004_seed_image_sets.sql`) are the core sets this section names:
  `card` (400, 800, 1200, 3:2, crop), `hero` (960, 1600, 2400), `thumbnail`
  (160, 320, 1:1, crop) and `content` (480, 800, 1200, 1600), each AVIF then
  the original's own format. WebP is offered as a format but not seeded: the
  encoder the kernel has (`image-webp`) writes lossless WebP only, which is
  larger than the JPEG it would stand in for.
- **The registry.** `services/image_style.rs` holds the stored styles and
  sets in memory, loaded at startup and reloaded on every server through the
  `ImageStyles` cache generation (as lens configurations are), so building
  an address and serving a derivative read no table. `services/image_set.rs`
  holds the set type, the `<picture>` builder (`picture`) and `sizes`.
- **Addresses.** The style segment is `<style>.<version>`, the version the
  first eight hex digits of a SHA-256 of the effect chain and the encoder's
  version (`image_style::version`), and a set's width and format is the
  synthesised style `<set>_<width>_<format>`, so a set's derivative is
  `/files/styles/card_800_avif.3fa9c2d1/<path>`. The record wrote
  `<set>_<width>_<format>_<hash>`: a dot separates the version because a
  style's machine name can never hold one (`is_style_name`), so no stored
  style's name can be read as a version, and one rule covers named styles,
  sets and the synthesised widths (`w400`, and `w400_avif` for a width in a
  format). A set's style is made only at the widths it lists (and its
  fallback), so its addresses cannot be used to make any size at all.
- **Old addresses.** A version that is not current answers `302` to the
  current address (a width a set no longer lists goes to the nearest one it
  does), after the access check, cached five minutes. An address without a
  version (every address before this run) is still served, at the style's
  current version and cached for a day, not a year: expand now, contract in
  a later release. The derivative is stored under its versioned name
  (`local://styles/<style>.<version>/<path>`), so stale bytes are never read
  again, and cron's `sweep_stale_derivatives` removes every versioned
  directory whose style now has another version or no longer resolves (on a
  hosted install one site's a run, each site in its turn).
  Unversioned directories, which the previous release reads and writes, are
  left for that later release.
- **Content type.** A derivative is served as the format it is written in
  (`image_style::output_format`): the last format its effects name, else the
  original's own, so a PNG's derivative is a PNG and the KNOWN-ISSUES bug of
  JPEG bytes served as `image/png` is gone. The encoder version moved to 2
  for that, so every style has a new version.
- **Dimensions.** `file_managed` gains `width` and `height` (migration
  `20261231022848_file_dimensions.sql`, expand only), the upright size read
  from the header at upload and, for a file stored before, recorded by the
  derivative route the first time it reads the original. A picture's `width`
  and `height` are the fallback width and its height at the set's ratio, or
  at the original's shape; with neither known they are left out.
- **The image look.** `prepare::images` builds each image's `picture` from
  the look's `image_set`, else its `image_style` (drawn as a single derivative
  as before), else the lens's set (`card` in `card`, `hero` in `hero`,
  `thumbnail` in `compact` and `search_result`, `content` elsewhere). The
  markup is `templates/looks/_picture.html`, included by `image`,
  `image_background`, `image_carousel` and `image_gallery`. Without the
  plugin the original is drawn alone, with its stored size.
- **`sizes`.** `spread_plan::cell_sizes` reads the spread's `cell_width` at
  each breakpoint before the rows are drawn and `cell_width::CellSizes` writes
  it widest first: a grid of 1, 2 and 4 columns across the whole viewport is
  `(min-width: 1024px) 25.00vw, (min-width: 768px) 50.00vw, 100vw`. B478l made
  the width a part of the content region ("Where it is (B478l)"). A lens
  outside a spread (an item page, a theme's `post_list`) still uses `100vw`,
  which can only make a browser fetch a larger width, never a blurred one.
- **Priority.** `Context::eager_first_image` marks the page's first spread,
  and `plan_display` marks the first image a row draws eager and fetched
  first: an `image` or `image_background` value, a gallery's or carousel's
  first image (the rest stay lazy), or one in a lens a reference draws.
  `DisplayTree::eager_image` says whether it found one, and a listing asks
  each row in turn until one has, so a first row with no image passes the
  mark to the next; a `gallery` spread's thumbnails take it the same way.
  Every other image is `loading="lazy" decoding="async"`, and every image of
  a `hero` lens is eager. `image_background` is eager only so: B478d drew it
  eager everywhere, which made every card of a grid drawn with it compete
  for the first fetch. The first spread is a gather's own
  page and a theme's `post_list` listing (the front page, a gather in `list`
  format); a tile and a page builder reference are not, as the page builder
  resolves its references by key in any order.
- **Fragment cache key.** `Context` carries `image_sizes` and
  `eager_first_image`, so both are in the key, and `cache_key_material` adds
  the versions of the image sets; each page records an `image_set:<name>`
  edge cache tag per set it drew with, which saving the set purges.
- **Crop.** A crop keeps the picture's centre. The focal point field this
  section mentions is not built: choosing which part of a photo a crop keeps
  was out of this run's scope.
- **The `responsive_image` filter** draws through `image_set::responsive_image`:
  a file entry, a `/files/` address (decoded once: the derivative address
  encodes the path again) or a bare file store path (the filter's older
  input), `set` naming a set (`content` when it names none), and its older
  `widths` form drawn through synthesised widths. Any other address, on this
  site or another, is drawn as a plain `<img>`.
- **The admin.** `routes/admin_image_style.rs` serves
  `/admin/config/image-styles`: the styles and sets, each added, edited and
  deleted through pipeline forms (CSRF checked) under `administer image
  styles`. A style's page previews the newest image the viewer may be served
  through the effects as the form holds them (`/admin/config/image-styles/preview`,
  made per request and never stored) and through the saved style; a set's page
  draws its `<picture>` of that image and shows the markup.
  A style with more effects than the form's four slots (an imported one) is
  drawn with a slot for each, so a save keeps its whole chain.
- **Widths a picture names.** The `<img>`'s `src` is the set's fallback width
  whenever the original is at least that wide, listed or not (the route makes
  a set's fallback as it makes its listed widths). A scale to a width that
  would make an image taller than 4096 pixels is drawn narrower by the
  effect, so such a width is left out of the `srcset`, and when every width
  is, the one kept is described at the width it is made: each `w`
  descriptor is the width of the bytes its address serves.
- **One address per derivative.** A synthesised width has one spelling
  (`w800`, `w800_jpeg`; never `w0800` or `w800_jpg`), so a public request
  cannot make and store one derivative under many names.
- **Gallery thumbnails.** The `gallery` spread draws each row's thumbnail
  through the `thumbnail` set with the cell's `sizes` while the plugin serves
  derivatives (the original otherwise), as the "Not yet" of section 4 left
  for this run.
- **Other addresses.** The Files listing's and the media API's thumbnails
  are the `thumbnail` style's versioned address (`image_style::derivative_url`)
  like every other producer, so an edit to the style changes them too.
- **Replaced originals.** New bytes stored under a managed file's id (a
  configuration import replacing an image) keep its URI, as before, and its
  stored derivatives are removed, so the next request makes them from the
  new bytes. A browser or CDN that cached the old derivative at that versioned
  address keeps it until it expires: an address that changes with the
  original's bytes is left for a later release.
- **Cost.** No statement, cache lookup or plugin call is added per row: the
  file batch reads two more columns. `performance_test` measures a card grid
  of photos at 5 and 20 rows with the same statements; the performance site
  does not run the plugin, so it measures the original path, and the picture
  path reads only the registry.

---

## 6. The display plan

```text
plan_display(input: DisplayInput) -> DisplayTree
```

`DisplayInput` holds everything the plan reads: the rows and their row
schema; the supporting data loaded for them (files, aliases, authors,
referenced items and categories); the gather display and its version; the
lens configurations, spread, look and layout definitions and image sets, with
their versions; the theme's breakpoints, tokens and settings version; field
visibility; the locale and time zone; the request time; the stage; the tenant;
the context heading level; whether this is the first spread on the page; and
the pager state and total.

One pure function: no database, no cache, no plugin, no clock. Its inputs are
loaded first, in batches (section 7). It returns a typed tree: the wrapper, groups,
rows, each row's lens layout, regions, field groups and fields, each field's
look, label and prepared values. Tera draws that tree and decides nothing.

- Fields are ordered by the lens configuration, never by the stored map.
- A field the viewer may not see is not in the tree: `field_visibility` comes
  from `apply_field_filtering`'s per type decisions, applied to each row, and
  to each referenced item at every depth.
- Settings in the tree are normalised values; no stored key that the schema
  does not declare appears.
- Raw HTML appears only in three node kinds the plan produces: `field.html`,
  `row.html` and `group.html`. Each holds either a text field's output from
  its own text format (already filtered by that format, as the item page
  prints it today, and not filtered again, so `full` stays byte identical) or
  look, group and lens template output after `Policy::Display`.
- The tree carries its cache keys (section 7).

**`Policy::Display`**, a new sanitiser policy in
`crates/kernel/src/content/filter.rs`, is `Policy::PageBuilder` plus what
display markup needs and nothing that runs or styles: `picture`, `source`
(`srcset`, `sizes`, `type`, `media`, `width`, `height`); on `img`, `srcset`,
`sizes`, `width`, `height`, `decoding`, `fetchpriority`; `button` (`type`),
`dialog`, `time` (`datetime`), `audio`, `video` and `track` with their
playback attributes; `id` (plan generated, prefixed); `tabindex` of `0` or
`-1`; `hidden`; `inert`; `aria-expanded`, `aria-controls`, `aria-current`,
`aria-sort`, `aria-selected`, `aria-orientation`, `aria-roledescription`,
`aria-live`, `aria-hidden`, `aria-labelledby`, `aria-describedby`,
`aria-disabled`, `aria-modal`; `data-*` attributes (inert data, and
`data-behaviour` naming a kernel behaviour); and `rel` from an allowlist
(`prev`, `next`, `nofollow`, `noopener`, `noreferrer`, `sponsored`, `ugc`,
`tag`, `author`), with `noopener` added to a `target="_blank"` link rather
than every `rel` being replaced. Still no `style`, no event handler
attribute, no `script`, no `form`.

**Structured data from plugins.** `trovato_seo` returns JSON-LD in a
`<script type="application/ld+json">` from `tap_item_view`
(`plugins/trovato_seo/src/lib.rs:93`). Before sanitising a plugin's string
output, the kernel takes out each such block, parses it as JSON (a block that
does not parse is dropped with a warning), and prints it again from the
parsed value with `<` escaped, so it survives and cannot close its element.
The item template keeps both variables with their meanings today:
`children` is the rendered fields followed by the sanitised plugin fragment,
and `plugin_output` is that fragment alone.

### Where it is (B478c)

The layer is `crates/kernel/src/display/`:

- `tree.rs`: `DisplayTree` (the `LensNode` and the edge cache tags of every
  lens it was drawn with, nested ones included), `RegionNode`, `Part` (a field or a group), `GroupNode`, `FieldNode`
  and `Prepared`, each look's prepared values (formatted text, plain text,
  links, list labels, telephones, files, references, targets, blocks, page
  builder output, sections). `Target` is a nested `LensNode` or, past the
  budget or on a cycle, a linked label.
- `lens.rs`: the kernel lenses (`full` only, this run), `Layout` (`stack`,
  `media_left`, `media_top`, `overlay`, `two_column`, each with its
  regions), `LensConfig` (`layout`, `fields`, `groups`), the generated
  default (every field in the type's field order, each with the look the
  item page drew it with), `validate` (strict, every refusal at once, group
  entries and look settings through `SettingsSchema`) and `read_lenient`.
- `looks.rs`: the kernel looks this run needs, each wrapping what the item
  page drew: `text_plain`, `text_formatted`, `link`, `list_label`,
  `contact_link`, `file_link`, `record_reference_template`,
  `reference_label`, `reference_lens`, `blocks`, `page_builder`, `compound`.
- `plan.rs`: `DisplayInput` (the item, the resolved lens, field visibility,
  the locale, the support data: files, referenced items, nested lens
  configurations, link aliases and page builder output, and the context:
  tenant, theme, theme settings version, stage and heading level) and
  `plan_display`. Nested lenses share one budget: depth 3, and an item
  already on the path drawn as its linked label. `cache_key` is the
  fragment cache key over every input, the theme's settings and the text
  formats included; it is built only when asked for, so a page that keeps
  no fragment pays nothing for it.
- `draw.rs`: fills `field.html` and `group.html` through each look, the
  template looks through their `elements/` templates.
- `load.rs`: loads the input in a fixed number of statements (the same ones
  the item page made), access checks every referenced item before it enters
  the input, plans and draws, and records the tree's `lens:<type>.<lens>`
  edge cache tags through the request's tag collector. A lens that uses a
  reference look loads its targets a batch per depth; a target shown as its
  linked label is loaded for its title only, and the files of the targets
  drawn through a lens are resolved in one more lookup.
- `store.rs`: the tables `lens_config` (what plugins ship) and
  `site_lens_config` (each site's own, which comes first, BG57 part S11), and
  the registry every render reads without a query, reloaded through the
  `lenses` cache generation, for one site when one site's lens changed; a stored
  configuration that no longer parses is left out with an error in the log
  and the type draws its default. A save purges only its own tag.
- `plugin_output.rs`: the plugin view output cleaner above.
- `lint.rs`: the template lint, applied to `lens/`, `looks/` and `spreads/`
  templates as they load. It reads whole tags as Tera does. `safe` may only
  end a tag that prints one plain path, and only `plugin_output` or the
  `html` of a field, group or row reached through a loop over `display`. A
  template that fails, or does not parse, is disabled with an error naming it;
  the template of the same name it overrides is loaded instead, or the page
  falls back to the next suggestion.

The config entity is `lens.<item_type>.<lens>` (`ConfigLens`), exported and
imported by `trovato config` after the item types, saved through the same
validation. The item page renders `lens/full--<type>--<id>.html`,
`lens/full--<type>.html` or `lens/full.html`; a theme's `elements/item*`
template, the page's template before lenses, still comes first at each
level, so no theme that overrides it changes (`item_template_suggestions`).
The stock templates walk `display.lens.regions` through one shared include,
`lens/_regions.html`, and `static/css/base.css` lays out every layout but
`stack`, which draws no wrapper; `children` and `plugin_output` keep their
meanings.

Departures from the text above:

- Kernel look output is not passed through `Policy::Display` again: it is
  built from escaped strings and text already filtered by its own format,
  and running it through ammonia would reserialise it, which `full` being
  byte identical forbids. `Policy::Display` cleans what is not the kernel's:
  a plugin's view output.
- `Policy::Display` is stricter than the list above: no `iframe` (the page
  builder's), no `target` (so no `rel` to add beside it), and `id` kept only
  with ammonia's `display-` prefix, which the id references
  (`aria-controls`, `aria-labelledby`, `aria-describedby`, a `#` link) get
  too, so they still name their element. `rel` also keeps `up`, which
  `trovato_book` writes.
- The JSON-LD blocks follow the cleaned markup, printed with `<`, `>` and `&`
  as JSON escapes and their keys in the parsed value's order.
- `tabs` and `accordion` groups are drawn as headed sections until the
  behaviours exist. Pseudo fields and page builder gather references in the
  shared budget were left for spreads, and B478e did not take them on (see
  "Where it is (B478e)", section 4): a gather draws its rows through a lens
  from B478e, each row planned with its own budget, and a reference's
  gather is not counted in the page's.
- An item drawn through a nested lens draws its fields, links and files,
  but not its own record reference template or page builder fields: those
  need the item's own page resolution and gathers, and wait for the shared
  budget, which spreads (B478e) did not add.
- `lens_config` was not tenant scoped. Since BG57 part S11 it holds what
  plugins ship, and each site's own lenses are in `site_lens_config`
  ([hosted-tenancy.md](hosted-tenancy.md), "What S11 built").
- The byte identity proof is a set of snapshots taken on the old renderer
  before any of this changed (`crates/kernel/tests/item_render_parity_test.rs`,
  twelve items of six types, each as an anonymous visitor and as an
  administrator), each snapshot that changed checked to hold the same field
  blocks in the type's field order and every other byte the same, rather than
  the old loop kept alive and run in type order.


---

## 7. Performance

- A spread of N rows costs the gather query, one batched load of the visible
  fields' supporting data (files, aliases, authors), and one batched load per
  reference kind (items, categories) per reference depth, at most three
  depths, plus the constant extras a spread declares (the letter bar),
  whatever N is. `performance_test` pins this two ways. It pins absolute
  counts, as it does for every page (`crates/kernel/tests/fixtures/performance_counts/`):
  each display page's statements, cache lookups and plugin calls are recorded
  exactly, and the expected display share (the batched loads above, zero
  plugin calls beyond the gather's own access pass) is written beside them.
  And it pins independence from N: the same page with 5 and with 20 rows of
  the same item types gives equal counts. The fixtures exercise the paths the
  budget claims: a grid of cards with an image field, rows that reference
  items and categories to depth 3, and a page builder gather reference whose
  rows include the containing item (the cycle).
- Running the gather is unchanged: its access pass checks each candidate row
  (`crates/kernel/src/gather/gather_service.rs:2409`), and a row the group
  and published steps leave undecided dispatches `tap_item_access`. The 5 and
  20 row test uses published items on the live stage, which the fast path
  decides, so it measures the display layer alone.
- Zero plugin calls in the plan and per row. Field access is decided per
  item type before the plan runs (one cached `tap_field_access` dispatch per
  distinct type, including types first met through a reference);
  `tap_item_view` is dispatched once by the item page, as today.
- A spread's stylesheets and module are attached once per page, and only on
  pages that use the spread, as component stylesheets are today.
- No render cache in 1.0. The plan is keyed so a fragment cache can be added
  later without changing it. A row's key is a hash of every input its
  fragment reads: the item revision; the revisions and labels of what it
  references, to depth 3; the lens configuration version; the versions of
  the looks, layout and image sets it uses; the field visibility signature;
  the locale and time zone; the request time rounded to the finest relative
  date granularity it shows (a row with both a "days ago" and a "minutes ago"
  date is keyed to the minute); the resolved heading level it starts at; the
  `sizes` value its images receive from the enclosing spread's `cell_width`
  and the content region; whether it is one link (`card_link`);
  the stage; the theme and its settings version; the tenant; and whether its
  images are eager. A spread's key adds
  the gather as it is stored (its description, which the wrapper prints, and
  its last save with the rest), the spread's name with its settings and cell
  width as they are read, the row keys in order, the pager state (the page
  size a visitor chose included) and total, and whether a filter emptied it
  (`spread_plan::cache_key`). A spread's definition has no version of its own:
  the kernel's change with a release. Theme and tenant are in both because
  [themes.md](themes.md) requires every in-process render cache to be keyed
  by tenant, and theme settings change the markup.
- The plan records, through the request's edge cache tag collector
  (`crates/kernel/src/edge_cache/tags.rs`, which today knows `site`, `items`
  and `item:<id>`), a tag for each piece of display configuration a response
  used: `lens:<item_type>.<lens>`, `gather_display:<query_id>`,
  `spread:<name>`, `look:<name>`, `image_set:<name>`. Saving one purges its
  tag, so only the pages drawn with it are fetched again. What every page
  uses (the theme's breakpoints and tokens) is already under `site`.

---

## 8. Plugins

A plugin may ship, by directory convention, validated at startup:

- spreads (`spreads/<name>.spread.toml`, templates and assets);
- looks (`looks/<name>.look.toml`);
- lens presets for its own item types (`lenses/<item_type>.<lens>.toml`),
  used as the generated default until a site builder saves a configuration;
- lens layouts (`lens/layouts/<name>.html` with a declared region list).

Each definition is read with `deny_unknown_fields`. A definition that fails to
parse or validate is disabled with an error in the log naming the file; the
server starts, and anything configured to use it falls back to the core
default (`list` with `summary`, or the field type's first look) with a
warning. Two plugins declaring one name: both are disabled, naming both files.
This differs from page builder components on purpose: a broken component
would change stored page content, a broken spread only a layout.

**A plugin may:**

- add spreads, looks, lens presets for its own types, and lens layouts;
- declare settings with the core kinds;
- ship stylesheets and one same origin ES module per spread;
- write the markup of a kernel behaviour on a page it draws (the map markup,
  "Maps"), which attaches that behaviour's module to the page (B627);
- declare the classes its templates and settings may emit.

**A plugin may not:**

- run code at render time (no tap is called by the plan);
- turn autoescaping off, or use `safe` on anything but the plan's
  `row.html`, `field.html` and `group.html`; a load time lint refuses any other
  `safe`, and spread output goes through `Policy::Display` as well;
- emit free CSS: no `style` attributes, no colours or lengths in settings;
  only tokens and its declared classes;
- ship a module for a look or a layout (they use kernel behaviours), inline
  script, a module from another origin, or anything that needs the
  Content Security Policy loosened. Display modules are served from the site
  itself (`'self'`), the one origin the policy's `script-src` names since
  B364 (`crates/kernel/src/middleware/security_headers.rs`);
- add setting kinds before 1.0;
- redefine a kernel spread, look, lens or layout name. A theme may restyle and
  override their templates.

### Where it is (B478i)

Section 8 shipped as written, with these paths and departures:

- **One loader per concept, shared with the kernel.** `display/plugin_defs.rs`
  reads each enabled plugin's `spreads/*.spread.toml`, `looks/*.look.toml`,
  `lenses/<item_type>.<lens>.toml` and `lens_layouts/<name>.toml` once, from
  `AppState::new` after the item types are synced and before the theme engine
  loads templates. Spreads and looks go through the kernel's own readers into
  the kernel's own registries (`spread::install`, `looks::install`), which a
  start replaces whole; renders read them without a lock held across the
  render. `plugin_defs::refusals` holds what was refused, as logged.
- **Templates** resolve from the plugin's `templates/` on the search path as
  before: `templates/spreads/`, `templates/looks/` and
  `templates/lens/layouts/`, the kernel's names. A plugin display template
  is named for a definition the same plugin declares (`<dir>/<name>.html`,
  `<dir>/<name>--<suffix>.html`, or under `<dir>/<name>/`), and no plugin
  ships a lens template (`lens/<lens>...`): its presets are data, drawn by
  the kernel's lens templates. So no plugin template draws in place of the
  kernel's or another plugin's (a `spreads/grid--front.html` would draw the
  kernel's grid for the gather `front`), and no plugin markup reaches an item
  page except through a cleaned look or layout. A definition whose template
  another enabled plugin also ships is refused.
- **Duplicates.** A plugin naming a kernel spread, look or layout is refused
  and the kernel's is kept; two plugins declaring one name both lose it,
  each refusal naming every file.
- **Refusals** disable only the definition, with an error naming the plugin,
  the file and the reason: a parse or validation failure, a setting kind
  that holds free text (`text`, `rich_text`, `url`, `image`, `link`, `list`,
  `reference`, `email`, `secret`: a plugin's settings choose, they never say),
  a missing template, stylesheet or module, a template the lint refuses
  (with its line), a template that pulls itself in again or extends or
  imports one that is not loaded (the theme engine disables such a template
  alone and the start goes on), a module that imports anything, a preset for a
  type the plugin does not declare or that does not validate against the
  type's fields. A gather naming a missing or disabled spread draws as
  `list` and a lens naming a missing look or layout draws with the type's
  default look or `stack`, each logged once per server (`plugin_defs::warn_once`).
- **The plugin lint** is `lint::check_plugin`: every kernel rule, `safe` only
  on `row.html`, `field.html` and `group.html` reached through a loop over the
  display tree, `include`, `import` and `extends` only of the plugin's own
  display templates named literally, and no inline `<script>`, `<style>`,
  `style` attribute, `on*` attribute, `javascript:` address, or `base`,
  `meta`, `link`, `iframe`, `object`, `embed`, `form`, `template`, `svg` or
  `math` element, the markup read with every tag removed so a tag cannot
  split a word past it (`<scr{{ "" }}ipt>`). The theme engine applies it,
  and the naming rule above, to every file under a plugin's display
  directories; the loader applies it to each definition's template and what
  it includes.
- **The second wall.** Every spread's template output, kernel and plugin,
  passes `Policy::Spread`: `Policy::Display` with ids as the spread wrote
  them (a spread names its rows for its behaviour and pager). The rows and
  cells it places are put in the context as slot markers and put back after
  cleaning (`display/walls.rs`), so the plan's markup is not rewritten, and a
  slot printed inside an attribute's value or name loses the attribute. A plugin look's
  output passes `Policy::Display`; a plugin layout's passes `Policy::Spread`
  with its fields and groups as slots. Kernel looks are not cleaned again, so
  `full` stays byte identical.
- **Classes.** A spread with no class rule of its own draws, from its
  settings, only the classes it declares: a `select` option's `class`, a true
  `boolean` as `spread-<name>--<setting>`, a token as
  `spread-<name>--<setting>-<token>` (`spread_plan::declared_classes`).
- **Assets.** A spread's stylesheets and module, a look's and a layout's
  stylesheets (a `stylesheets` key, by addition) are served from
  `/static/plugins/<name>/` and attached once per page, only where drawn,
  through the trees (`DisplayTree::stylesheets`, `Listing::stylesheets`).
  The Content Security Policy is unchanged.
- **Layouts.** `lens::Layout` gains `Plugin(name)`, stored as its name; one no
  enabled plugin declares reads as `stack`. A field with no region goes in
  `body`, or the layout's first region when it has none. Layouts take no
  constraints or settings in 1.0.
- **Presets** are read by `store::resolve` after a stored configuration and
  before the generated default, never written to `lens_config`.
- **The example** is `plugins/trovato_display_example` (its `README.md` is
  the author's guide); `plugins/test_display_refusals` holds one definition
  per refusal; `crates/kernel/tests/plugin_display_test.rs` runs both.
- **Cost.** `performance_test`,
  `a_plugin_spread_and_deep_references_cost_the_same_at_5_and_20_rows`: the
  example's `ribbon` through `card`, and a `list` whose rows each draw the
  next item through `compact` to depth 3, each pinned in absolute counts
  with zero plugin calls and the same statements at 5 and 20 rows; the
  carousel's pinned counts assert zero plugin calls too. A grid of image
  cards was already measured (B478h). The page builder gather cycle is not
  measured: page builder references are not yet in the shared traversal
  budget (B478e, "Not yet"), so there is no cycle path to pin.
- **Not yet:** plugin setting kinds (after 1.0), a layout's own constraints,
  and cache lookups on nested references grow with the rows (two per row at
  depth 3; statements do not).

---

## 9. What is proved, and what is not

**Proved in Lean (B400g)**, over a model of the display plan that imports the
item access model of B400a. B400g builds what does not exist yet: the part of
gather it needs and a model of field access (the per type, deny wins
`tap_field_access` aggregation), from which `field_visibility` is derived; no
Lean gather or field access model exists today.

- **No denied field reaches a template**: a field that `field_visibility`
  denies is in no node of the tree, including through references and
  nesting; `field_visibility` denies every field the field access model
  denies; and no part of a referenced item the access model denies to the
  viewer (label, id, image, lens) is in the tree.
- **Settings soundness**: every default validates; a validated value is in its
  kind's domain; declared constraints hold after normalisation; an undeclared
  key never reaches the tree.
- **The escaping boundary**: the only raw nodes are text format output and
  `Policy::Display` output, both produced by the plan. The template lint is the stated bridge from the
  model to Tera.
- **Cache key completeness and determinism**: the plan is a function of
  `DisplayInput`; two inputs that agree on everything a row's key covers give
  that row the same subtree, and likewise for a spread's key.
- **Termination**: nested references and page builder gather references
  end, by the shared depth limit and the cycle check over items and gathers
  on the path.
- **Heading outline**: no heading in the tree is more than one level below
  its context, and none is below `h6`.
- **Carousel navigation**: with loop, next and previous are bijections on the
  slides and inverse to each other; without loop they clamp at the ends; the
  shown count equals the index plus one.

A differential test runs the Rust `plan_display` against cases generated from
the Lean model, as B400a does for the access rule.

**Not proved:** Tera's own escaping, browser behaviour, and visual
correctness. Those are covered by the template lint, axe checks, end to end
tests of every interactive spread with keyboard and without JavaScript, and
screenshots in each core theme.

---

## The plan

| Run | Delivers |
|---|---|
| B478b | The shared settings schema: new kinds, constraints, responsive values, theme breakpoints, generated forms; page builder moved onto it with no change to stored pages. |
| B478c | Lenses and the display plan: the `lens` config entity, generated defaults, `plan_display`, `Policy::Display`, the template lint (from the first template on), the item page through `full` (byte identical in field order), plugin view output sanitised. Fixes the field order and raw plugin output bugs. |
| B478d | The looks catalogue, kernel behaviours, the core lenses; teasers, feeds and the theme `post_list` shapes moved onto `summary`, `card`, `compact` and `feed`. The image look draws the original (the no plugin path) until B478h. |
| B478e | Spreads core: `list`, `grid`, `table`, the wrapper (grouping, header, footer, tokens, summary, empty, exposed form), pagers, exposed sorts, `offset`, first rows lens, `format` read as a spread, tiles and page builder references. Fixes the grid fallback, Unformatted, header and footer, empty text and pager style bugs. |
| B478f | `carousel`, `gallery`, `accordion`, `tabs`. |
| B478g | `masonry`, `calendar`, `timeline`, `a_to_z`, and paging by window. |
| B478h | Image sets (`srcset`, `sizes` from `cell_width`, ratio and crop) and the image style bugs (AVIF and WebP URLs, content type, stale derivatives, admin screen). |
| B478i | Plugin spreads, looks, lens presets and layouts, with the lint applied to plugin templates; the 5 and 20 row performance proof. |
| B478j | The no code admin: spread, lens and look choice with a live preview. |
| B547 | The page wide lightbox (`sequence`, `group_label`, the crossfade and the in place full file), the `open_in_maps` look and its behaviour, the stock theme's sticky bar (`docs/design/themes.md`). |
| B627 | Maps: the `map` look, the tile server and the markup a plugin's page writes. |
| B628 | A list with its map: the `map` spread and the same markup for a plugin's page. |
| B478l | Page sizes a visitor chooses, a text for no matches, links that name their item, a card that is one link, the `cell_width` grammar over the content region, the level of a tile's title. |
| B400g | The Lean proof and its differential test. |
