# trovato_display_example

The worked example of a plugin that adds to how pages look. It adds a
spread, a look, a lens layout and a lens preset, and none of them is code:
each is a file the kernel reads and checks at startup, drawn at render time
with no call into the plugin. The design is section 8 of
[docs/design/display.md](../../docs/design/display.md); this is how to use it.

| What | Declared in | Drawn by | Styled by |
|---|---|---|---|
| The `ribbon` spread: a gather's rows side by side, a separator between them, optionally a count | `spreads/ribbon.spread.toml` | `templates/spreads/ribbon.html` | `static/css/ribbon.css`, and `static/js/ribbon.js`, its one module |
| The `initials` look: a text value or a title as its initials in a badge | `looks/initials.look.toml` | `templates/looks/initials.html` | `static/css/initials.css` |
| The `badge` lens layout: a `badge` region beside `body` | `lens_layouts/badge.toml` | `templates/lens/layouts/badge.html` | `static/css/badge.css` |
| The `card` lens of the plugin's own `display_example_person` type | `lenses/display_example_person.card.toml` | the kernel's `lens/card.html` | |

`src/lib.rs` declares the `display_example_person` type (`tap_item_info`),
because a plugin presets lenses only for item types it declares, and draws the
one thing here that is code: `Recent people`, a live page builder block
(`components/recent-people.component.toml`, `tap_component`). Drag it onto a page
and it lists the people added last, up to date on every visit. Live blocks are
explained in
[docs/plugin-development.md](../../docs/plugin-development.md#live-blocks).

## Trying it

```sh
cargo build --target wasm32-wasip1 --release -p trovato_display_example
cp target/wasm32-wasip1/release/trovato_display_example.wasm plugins/trovato_display_example/
trovato plugin enable trovato_display_example   # then restart: definitions are read at startup
```

Make a few people, then a gather whose display names the spread and a lens:

```json
{
  "spread": { "name": "ribbon", "settings": { "separator": "slash", "show_count": true } },
  "row": { "lens": "card" }
}
```

Each person is drawn through the `card` preset: the `badge` layout, the name
through `initials` in the badge, the name and role beside it. Any other lens
can use the look: a lens configuration entry `{ "field": "title", "look":
"initials" }`.

## A spread

```toml
label = "Ribbon"
rows = "items"            # items, records or both
row_mode = "lens"         # lens, fields or both
template = "spreads/ribbon.html"
stylesheets = ["css/ribbon.css"]
module = "js/ribbon.js"   # at most one, a same origin ES module
classes = ["spread-ribbon--separator-dot", "spread-ribbon--show_count"]
cell_width = "1/1"        # the cell's part of the content region, for image sizes

[[settings]]
name = "separator"
type = "select"
default = "dot"
options = [{ value = "dot", label = "Dot", class = "spread-ribbon--separator-dot" }]
```

The keys are the kernel's own spreads' (`crates/kernel/spreads/*.spread.toml`),
read by the same reader with `deny_unknown_fields`. The template receives
`display`, the spread tree the kernel planned: `display.classes`,
`display.settings`, `display.sections` (each with `headings` and `rows`),
each row's `html` already drawn through its lens, `display.rows_id`,
`display.row_count`. Print a row with `{{ row.html | safe }}`; everything
else is escaped.

**Classes come from settings, never as text.** A spread with no rule of its
own in the kernel draws `spread spread--<name>` and, from its settings, only
classes it declares in `classes`: a `select` option's `class`; a true
`boolean` as `spread-<name>--<setting>`; a `spacing`, `color` or
`aspect_ratio` token as `spread-<name>--<setting>-<token>`.

**The module** is attached once, only on a page that draws the spread, as
`<script type="module" src="/static/plugins/<plugin>/<path>">`. It is one
module and imports nothing (no `import` or `export ... from`, static or
dynamic), so nothing it pulls in loads from anywhere unchecked.

## A look

```toml
label = "Initials"
accepts = ["text", "title"]   # field types, and the pseudo fields title, type, author, read_more, excerpt
template = "looks/initials.html"
stylesheets = ["css/initials.css"]
classes = ["look-initials--large"]   # what a lens may add to the field
```

The template receives `display.values` (each value the kernel prepared: its
`text` and the item's `href`, never stored markup) and `display.settings`.
The kernel draws the label, joins several values and leaves out an empty
field around it. A plugin look ships no module; it may name one of the
kernel's behaviours (`behaviour = "lightbox"`).

## A lens layout and a lens preset

A layout declares its `label`, its `regions` and its `stylesheets`; its
template receives `display.lens` with `regions`, each with its fields and
groups already drawn: print `{{ part.field.html | safe }}` and
`{{ part.group.html | safe }}`. A field with no region goes in `body`, or
the first region when there is no `body`.

A preset, `lenses/<item_type>.<lens>.toml`, is a lens configuration
(`layout`, `fields`, `groups`) for an item type this plugin declares. It is
the default until a site builder saves their own configuration of that lens,
which always wins; the preset is never written to the site, so enabling,
upgrading or reinstalling the plugin never replaces what was saved.

## Settings

A plugin's settings use the kinds that choose rather than say: `boolean`,
`integer`, `number`, `duration`, `select`, `heading_level`, `spacing` (a gap
token), `aspect_ratio`, `color` (a theme colour token), `field`, `lens`,
`look`, `image_set`, and `responsive` of those. Free text (`text`, `url`,
`rich_text`, ...) is refused: a setting may only choose design tokens and
declared classes. No plugin adds a kind before 1.0.

## The walls

At startup the kernel refuses, and logs with the file and the reason, a
definition that:

- uses a kernel name (`grid`, `title`, `stack`) or a name another plugin
  also declares (then both lose it);
- has an unknown key, a setting kind outside the list above, a default that
  does not validate, or a missing template, stylesheet or module;
- has a template that prints anything but `row.html`, `field.html` or
  `group.html` with `safe`, pulls in a template that is not one of the
  plugin's own display templates, or carries an inline `<script>`, a
  `<style>`, a `style` attribute, an `on...=` attribute, a `javascript:`
  address, or a `base`, `meta`, `link`, `iframe`, `object`, `embed`, `form`,
  `template`, `svg` or `math` element;
- has a template not named for it (`spreads/<name>.html`,
  `spreads/<name>--<gather>.html`, or a partial under `spreads/<name>/`; the
  same under `looks/` and `lens/layouts/`). A plugin ships no lens template:
  its lens presets are drawn by the kernel's;
- ships a module that imports anything (another file of its own included).

Only that definition is disabled; the site and every other definition keep
working, and a gather or lens that names it draws with the kernel's default
(the `list` spread, the field type's first look) and says so once in the log.
Whatever a template writes passes the display sanitiser before the page sees
it, so markup the lint cannot see (a `<script>` built from two halves) is
removed too.
