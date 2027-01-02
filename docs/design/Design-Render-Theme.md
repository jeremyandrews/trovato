# Trovato Design: Render Tree & Forms

Plugins describe output as data, and the kernel turns that data into HTML. A
plugin returns a JSON render element, never a string of markup it expects the
page to trust, so the kernel decides which tags, attributes and text formats
reach the reader. The same rule shapes forms: a form is a typed structure that
the kernel builds, lets plugins alter, validates and renders. The page around
all of this is a set of Tera templates that a theme can override.

For the theme system itself (choosing a theme, settings, per site stylesheets)
see [themes.md](themes.md). This document covers the template engine, the render
tree, the variables a template receives, and the Form API. How items, fields and
gather results are to be shown (spreads, lenses, looks and the display plan
that replaces the field dump and the teaser code) is designed in
[display.md](display.md).

---

## The Render Tree

### Why no opaque strings

If a plugin could return arbitrary HTML, every body field with a `format` key
that nobody filtered would be a stored cross site scripting hole. So a plugin
returns a render element, and the kernel sanitizes it on the way to HTML.

### The render element

A render element is a JSON object. Keys that start with `#` are properties, and
every other key is a named child element (`RenderElement` in
`crates/plugin-sdk/src/render.rs`).

| Key | Meaning |
|---|---|
| `#type` | The element type, such as `container` or `markup`. Selects the template. |
| `#weight` | Sort order among siblings. Lower comes first. |
| `#tag` | The HTML tag a `markup` element uses. |
| `#value` | The text or markup inside the element. |
| `#format` | The text format `#value` is filtered through. |
| `#attributes` | HTML attributes, such as `class`. |

```json
{
    "#type": "container",
    "#attributes": {"class": ["item", "article"]},
    "title": {"#type": "markup", "#tag": "h2", "#value": "My Article"},
    "body": {"#type": "markup", "#value": "<p>User content...</p>", "#format": "filtered_html"}
}
```

The SDK's `render` module has builders so a plugin does not write this JSON by
hand.

### The pipeline

1. **Build.** When an item page loads, `ItemService::load_for_view` checks
   access, puts the translation into the page's language over the item, drops
   fields the viewer may not see, and dispatches `tap_item_view` to every plugin
   that exports it. Each plugin's output is collected.
2. **Draw.** `ThemeEngine::render_plugin_output` takes one plugin's output. A
   JSON object with a `#type` is parsed as a render element and drawn through
   `RenderTreeConsumer`. Anything else is returned as the plugin gave it. A tree
   that fails to render is logged and left out.
3. **Sanitize, while drawing.** The consumer treats everything a plugin put in
   the tree as untrusted:
   - `#value` goes through the text format named by `#format`
     (`FilterPipeline::for_format`). With no `#format` it is plain text, so
     HTML is escaped. `filtered_html` keeps an allowlist of tags. `full_html`
     is cleaned by a permissive fixed allowlist and is never passed through
     raw. A format name the site does not know falls back to plain text.
   - `#tag` is clamped to a list of safe tags, and anything else becomes
     `span`.
   - Attribute names are checked, `href` and `src` values are checked against
     allowed URL schemes, and class values are escaped.
4. **Render.** Children are sorted by `#weight` (equal weights keep key order)
   and drawn first. The element's own HTML comes from the Tera template
   `elements/{#type}.html` when one exists. Otherwise the consumer draws it
   inline: `container` as a `div`, or a `section` when it has a heading child;
   `markup` as its clamped tag; any other type as `article` (types that start
   with `item`), `nav`, `section` or `div`, with an `element--{type}` class.

The kernel then puts the output in the item template as described under
"Plugin Output on the Item Template" below. No tap alters the tree between
steps 1 and 2. A plugin that wants to change another plugin's output does it by
its own output, not by rewriting the other's tree.

### Template resolution

The kernel uses Tera. `ThemeEngine` (`crates/kernel/src/theme/engine.rs`) holds
the compiled templates for the active theme laid over the stock templates in
`templates/`, which `TEMPLATES_DIR` can extend as a search path. A theme's own
`templates/` directory overrides stock files of the same name; see
[themes.md](themes.md).

A page or an item asks for a list of template names, most specific first, and
`resolve_template` returns the first one that exists. The answer is cached per
theme in a concurrent map. A miss is not cached, so a template added during
development is found.

| Kind | Suggestions, most specific first |
|---|---|
| Item | `elements/item--{type}--{id}`, `lens/full--{type}--{id}`, `elements/item--{type}`, `lens/full--{type}`, `elements/item`, `lens/full`: a theme's `elements/item*` override first at each level, the kernel shipping the `lens/full*` ones ([display.md](display.md)) |
| Page | `page--{path}` with `/` written as `--`, then `page--admin` for an `/admin` path, then `page` |
| Tile | `elements/tile--{type}--{machine_name}`, `elements/tile--{type}` |

A form is drawn from `form/{element type}.html`, or from `admin/form/` for a
form whose action is under `/admin`.

### Template directory

| Path under `templates/` | What it holds |
|---|---|
| `base.html`, `page.html`, `page--admin.html`, `page--front.html` | The page layouts. |
| `elements/` | Render element templates, the item templates, tiles, comments. |
| `gather/` | Gather query and row templates, and the pager. |
| `form/`, `admin/form/` | One template per form element type, for public and admin forms. |
| `macros/` | Shared Tera macros (`elements.html`, `menu.html`, `pager.html`). |
| `admin/` | Admin screens. |
| `pb/` | Page builder components. |
| `email/` | Mail templates. |
| `error.html`, `error--404.html`, `maintenance.html`, `search.html` | Single purpose pages. |

A text filter is also available inside templates: `{{ value | text_format(format="filtered_html") }}`
runs a value through the same pipeline a `#format` does, and its result is
already sanitized, so it needs no `| safe`.

---

## The Render Context

Every template receives variables the kernel builds for it. This part lists them, grouped by what they describe.

### Language in the Render Context

The kernel resolves a language per request and hands the render context enough to
keep a reader inside it. Six variables, and one rule about who owns two of them.

| Variable | What it holds |
|---|---|
| `active_language` | The language this response was negotiated in. |
| `text_direction` | `ltr` or `rtl`, for the same language. |
| `default_language` | The site's default language code. |
| `available_languages` | Every language the site is configured for. |
| `available_translations` | On an item page or the front page: `{language, path}` for every language this page exists in, default included. What a language switcher is built from. |
| `hreflang_links` | The same facts as `<link rel="alternate">` data. Absent when the page exists in only one language. |

`active_language` and `text_direction` belong to the **route**, which is the only
thing that knows the language the response was actually negotiated in.
`inject_site_context` supplies the site default only when the context does not
already carry one. Inserting them unconditionally would let the order of two
lines decide whether a translated page announced itself correctly.

**A route sets them before calling `inject_site_context`.** The fallback rule
makes the *value* order-independent, which is not the same as making the *call*
order-independent: the helper reads the language back out of the context and
builds the localized menus from it. A language inserted afterwards still reaches
`<html lang>` and reaches nothing derived from it, which is a page announcing one
language over navigation built for another.

`available_translations` gives the default language's canonical alias verbatim and
every other language that same address behind a `/{lang}` prefix, which is how the
prefix negotiator reads it back. Only languages the page actually exists in are
listed: an `hreflang` naming an address that 404s is worse than no tag at all,
because a crawler acts on it.

On the front page the addresses are the front page's own, `/` and `/{lang}/`, not
the configured item's alias. The reader asked for the front page; a switcher that
lands them on `/it/whatever-the-item-is-called` has moved them somewhere else.

### Paths in the Render Context

Two paths, and they are not the same path.

- `current_path` is what the request was rewritten *to*. On an item reached
  through an alias it is `/item/{uuid}`. Routes need it; it is the address the
  handler is serving.
- `requested_path` is the address as asked for, before a language prefix was
  stripped and before an alias was resolved. `/it/why` stays `/it/why`.

Match a menu link against `requested_path`. A menu links to `/why`, and by the
time the page renders `current_path` is `/item/{uuid}`, so the two can never be
equal and the active trail is dead on every aliased page. `requested_path` falls
back to `current_path` where a route does not know better, so a template can read
it unconditionally.

### The Viewer in the Render Context

Every page template and every item template gets `viewer`, built by one function
(`theme::Viewer::of`) from the request's `UserContext`:

| Key | What it holds |
|---|---|
| `viewer.id` | The user's id as a string; `null` for an anonymous visitor. |
| `viewer.authenticated` | Whether the viewer is signed in. |
| `viewer.roles` | The names of the viewer's roles, sorted: `anonymous` for a visitor; every assigned role plus `authenticated` for a member, each by machine name. |

```jinja
{% if viewer.authenticated %}
  <a href="/user/{{ viewer.id }}/subscriptions">My subscriptions</a>
{% endif %}
```

It is the only viewer data a template gets through `viewer`, on purpose. No email,
no display name, no permission list, no session or token: what a template never
receives it cannot print, and a theme is not where access is decided. A per-viewer
control drawn from `viewer.roles` is a convenience; the page it leads to still
checks for itself. The role names come from the permission service's cache,
loaded with the permissions, so `viewer` costs no query on a warm cache. The item
route builds it from the viewer it already loaded, so one request loads its
viewer once.

`user_authenticated`, `user_can_access_admin` and `csrf_token` sit
beside `viewer`, with one more page template key:

| Key | What it holds |
|---|---|
| `user_authenticated` | Whether the viewer is signed in. |
| `user_name` | The name shown for the signed-in viewer: their display name when they set one, else their account name (`users.name`). Set only when the viewer is signed in; an anonymous visitor's context has no `user_name` key at all, so test it with `is defined`. |
| `user_can_access_admin` | Whether the viewer may open `/admin`. |
| `csrf_token` | The session's form token, for the logout form; signed-in only. |

```jinja
{% if user_name is defined %}Logged in as {{ user_name }}{% endif %}
```

`user_name` is a key of its own and stays one: it is not a field of `viewer`. It
comes from the user record the viewer was built from, so it costs no query, and it
is the name shown for the account and nothing else; no other account field
reaches a template this way. It is user input, so print it with autoescape on,
never with `| safe`.
It is set wherever `user_authenticated` is, which is every page template rendered
through `inject_site_context`; an item template gets neither.

### The Author on the Item Template, and on a Gather Row

An item template gets `author`, resolved through `UserService::author_views`,
which reads the same user cache `/api/item`'s `include=author` uses, so a theme
prints who wrote the page without hardcoding a name or printing
`item.author_id`. The shipped `lens/full.html` and `lens/full--blog.html`
print it:

| Key | What it holds |
|---|---|
| `author.name` | The name shown for the author: their display name when they set one, else their account name (`users.name`). The anonymous sentinel account has its own row and display name; an id matching no user row at all gets the kernel's anonymous display name. Never empty. |
| `author.url` | `/user/{id}`, present only when this viewer holds `access user profiles`. Absent (not an empty string) otherwise, and always absent for the anonymous sentinel: there is no profile to send a visitor to. |

```jinja
{% if author %}
  <span class="item__author">by
    {% if author.url %}<a href="{{ author.url }}">{{ author.name }}</a>
    {% else %}{{ author.name }}{% endif %}
  </span>
{% endif %}
```

A gather row carries the same shape under `row.author`. Authors the user cache
holds cost no query; the rest of the page's authors load in one query together
(never one per row), the way `resolve_row_urls` already resolves `row.url`. See
`gather/row.html` and `gather/query--blog_listing.html`. A gather that defines its own include named
`author` keeps it: the byline never replaces a key the gather already set. Only the display name and this
access-checked URL ever reach either template: no mail address, no other
`User` field, and no login name when a display name is set: `author.name` is
always the one name to show a reader, never both.

### Every Item Row and Search Result Carries `url`

Every item row a gather returns, and every row `templates/search.html` lists,
carries `url`: its URL alias when it has one, `/item/{id}` otherwise, already
prefixed for the page's language. Both are resolved by the same helper,
`UrlAlias::canonical_urls_for_ids`, once for the whole page of rows or
results, never one lookup per row. A theme must link `row.url` or
`result.url` and never build `/item/{id}` itself: that address works, but it
throws away the friendly one the site actually wants shown, and it leaves the
language prefix for the template to get wrong. `id` stays on the row too, for
a theme that needs it for something other than the link.

### Gather Rows Carry Their Files

An item row a gather returns carries `files` when one of its `File` fields
names a file it may show, shaped like the item page's `referenced_files`:
`{field_name: [{id, url, filename, mime, size, alt}]}`, so a teaser list prints an
image and its alternative text with nothing but a template. The whole page
of rows costs one query, however many rows and files it holds. A file is
given to a row only when that row's item references it, and to an
administrator: the row already passed item access, so this is a stricter
form of the rule `/files/{path}` serves a file by. A translation that names a
file its item does not reference shows no image to anyone else, for the same
reason. A row with no such file has no `files` key, and a gather that
defines its own `files` (a column or an include of that name) keeps it. The
bare file id stays in `row.fields.<field>`.

```jinja
{% for row in rows %}
  <article class="teaser">
    {% set photo = row.files.field_photo | default(value=[]) | first %}
    {% if photo %}
      <img src="{{ photo.url }}" alt="{{ photo.alt | default(value='') }}">
    {% endif %}
    <h2><a href="{{ row.url }}">{{ row.title }}</a></h2>
  </article>
{% endfor %}
```

The field is read from `row.fields.<field>` when the gather selects the
whole item (no `fields` list, the usual case), or from `row.<field>` when it
projects `fields.<field>` on its own, unlabelled; such a gather must also
project `id`. A row's type is its `type` column, else the gather's
`item_type`.

### Breadcrumbs

An item page and a gather page get `breadcrumbs`, a list of `{path, title}`
built from the address the page was asked at (an item asked for at
`/item/{uuid}` uses its alias): `Home`, then each parent segment of that
address that is a page the viewer may open (an item alias, a gather page
reached through its alias, a plugin's page route), titled as that page is,
then the page itself, which
also carries `current: true`. A segment that is no page, or one the viewer may
not see, is left out, so `/blog/2026/post` under a `/blog` page is
`Home › Blog › Post`; every path already has the language prefix, and the
front page has no trail. The kernel's `page.html` links every crumb but the
last and marks the last `aria-current="page"`.

### Plugin Output on the Item Template

A string answer from `tap_item_view` reaches the page unsanitized today; the
display layer sanitizes it ([display.md](display.md#3-lenses)).

An item template gets two strings of rendered HTML:

- `children`: the generic field dump, followed by every plugin's `tap_item_view`
  output. A template that prints only `children` prints the whole page body.
- `plugin_output`: the plugin output alone, the same string `children` ends with.

A theme that lays out its own fields prints `plugin_output` and not `children`,
and keeps every plugin's contribution (a series navigation, a CFP badge, JSON-LD)
without printing each field twice. Both are kernel-rendered and already
sanitized, so both are printed with `| safe` and a `{# SAFE: ... #}` comment.

A text field's format, stored beside it as `<name>_format`, is part of that field
and is not printed as a field of its own when the type declares `<name>` as text.

A `File` field is printed in `children` as the files it holds, never as the
stored file id: an `image/*` file as `<img loading="lazy">` with the file's
alternative text, or the item's title when the file has none, and any other
file as a link to its `/files/{path}` address named by its filename, with its
size. The files come from the same lookup as `referenced_files`, so a file the
viewer may not be served, or an id naming no file, is left out of both.

### The Comment Thread in the Render Context

`routes::comment::render_thread` builds `elements/comments.html`'s context; the
reply, edit and delete pages (`comment-page.html`) build the same shape for one
comment. Each comment in `comments` (and the single `comment` the other pages
carry) is as below. The reply page also has `preview` when the writer asked for
one: the comment being written, which has no `id` yet, with `author_name`,
`created`, `subject`, `body_html`, `fields` and `fields_html`, each as in this
table.

| Key | What it holds |
|---|---|
| `comment.id` | The comment's id. |
| `comment.depth` | Thread depth, for indentation; absent on the single-comment pages. |
| `comment.created` | Unix timestamp. |
| `comment.author_name` | The name shown for the author: their display name when they set one, else their account name, or absent for one the kernel could not look up. |
| `comment.subject` | The comment's optional plain text subject, or absent when it has none. It is user input and is never passed through a text format, so it is printed with autoescape on (`{{ comment.subject }}`), never `| safe`. It is the one field here that is printed escaped, where `body_html` is printed with `| safe` for the opposite reason. |
| `comment.body_html` | The body, already rendered and sanitized by its text format. Printed with `| safe`. |
| `comment.fields_html` | The fields the comment's type adds, drawn by its display settings, without those this viewer may not see. Printed with `| safe`. Empty when there are none. |
| `comment.fields` | The same values by field name, for a template that draws them itself. They are what was typed: print them with autoescape on. |
| `comment.can_edit` / `comment.can_delete` | Whether an Edit/Delete link should be shown; absent on the single-comment pages. |
| `comment.in_reply_to` | From depth 4, the name of the author of the comment it answers when that comment is on the same page; absent on the single-comment pages. |
| `comment.in_reply_to_earlier_page` | From depth 4, true when the comment it answers is on an earlier page of the thread. |
| `comment.replies_follow` / `comment.lists_closed` | Where the comment sits in nested lists: whether its replies follow (its `<li>` stays open around their `<ol>`), and how many reply lists close after it; absent on the single-comment pages. |

```jinja
{% if comment.subject %}<span class="comment__subject">{{ comment.subject }}</span>{% endif %}
```

### Menus in the Render Context

Every config menu reaches templates, by name, as a tree:

| Variable | What it holds |
|---|---|
| `menus_by_name` | Menu name to the menu's links as a tree. Each link is `{title, path, active, children}`, weight ordered, filtered for the viewer, localized. Every menu the stage has is present, empty when the viewer may follow none of its links. |
| `menus_by_parent` | Parent path to the plugin entries registered under it that this viewer may see, as trees of the same shape. `menus_by_parent["/user"]` are the account entries. A site may have renamed, moved or hidden an entry ([menus.md](menus.md#entries-of-plugins)); each is where the site puts it. |
| `account_in_tiles` | True when a tile draws the account links, so the template draws none. A page template that never reads it is taken to draw the main, footer and account menus itself ([menus.md](menus.md#who-draws-a-menu)). |
| `menus_tree` | The plugin root entries as a tree of the same shape. Empty on a hosted network, where they are never a site's navigation. |
| `main_menu`, `footer_menu`, `main_menu_owned`, `menus` | Also present: the `main` and `footer` menus flat, whether a `main` menu exists, and the plugin root entries flat (none on a hosted network). Where a tile draws the main menu, `main_menu`, `menus` and `menus_tree` are empty and `main_menu_owned` is false, so a header draws none; `menus_by_name.main` has the links. Where a tile draws the footer menu, `footer_menu` is empty. `menus_by_name.user` is another name for the `account` menu. |

**One active rule.** `active` is computed in Rust (`menu::navigation::is_active`):
the requested path is the link path, or starts with the link path followed by
`/`; `/` matches only itself. A template prints it and never recomputes it.

**Plugin entries.** One rule decides whether a plugin entry is a link for a
viewer (`menu::nav_entry_for`): it is visible, the viewer holds its permission
(or it has none, or the viewer is an administrator), and its path can be
followed. A `{uid}` segment becomes the signed-in viewer's id; `{uid}` for an
anonymous viewer, or any other `{...}` segment, leaves the entry out. Root
entries and children go through the same rule.

**A menu tile** (`tile_type: menu`) renders `menus_by_name[menu_name]` through
`elements/tile--menu.html`, overridable per tile as
`elements/tile--menu--{machine_name}.html`. One whose config has a `display`
is drawn through `elements/tile--<display>.html` instead: a docs display, or one of the six
standard menus' ([menus.md](menus.md#the-standard-menus)). Tile rendering takes one
`TileRenderContext` (the viewer, the language, the role names tile visibility
matches, and the menus already built), so a tile never reloads what the page
has.

**Tile visibility** (`Tile::is_visible`) combines `paths`/`paths_exclude`,
`roles` and `audience` rules in a tile's `visibility` JSON; a tile with none of
these, or `{}`, is visible to everyone. `audience` (`"anonymous"` or
`"authenticated"`) is the login tile case: shown only to a signed-out visitor,
or only to a signed-in one, decided from the viewer's actual signed-in state,
not from `user_roles`: every viewer, signed in or not, can carry the
`anonymous` role there (`routes::helpers::inject_site_context` seeds it
unconditionally, then adds `authenticated` and `administrator` as they
apply), so a role rule alone cannot mean "anonymous only". The tile admin form
exposes `audience` as a "Show to" field, merged into the tile's stored
`visibility` so an existing `paths` or `roles` rule (set through `config
import`, which the form has no control for) survives an edit.

`item_types` (`["article", "recipe"]`) shows a tile only on a page showing an
item of one of those types. A page showing no item never matches, and an empty list is no rule. The
tile form exposes it as "Content types", a comma-separated list of machine
names.

### Gather Tiles

**A gather tile** (`tile_type: gather_query`) lists the first rows of the
gather its config names, rendered on the server through
`elements/tile--gather_query.html` and overridable per tile as
`elements/tile--gather_query--{machine_name}.html`. Its config is
`query_id` and `items`, the number of rows, from 1 to 50 and 5 when absent.
The tile form and `config import` both refuse any other count.

The gather runs once per tile, through `routes::gather::execute_query_only`,
the same path its JSON response and feed take: authorized for the viewer,
filtered by item access, on the viewer's stages, in the page's language, with
`current_user` meaning the viewer. Only the page size changes: the tile asks
for page 1 with `items` rows. It is not the full gather page. A tile has no
pager and no exposed filters; a gather that needs them is better linked than
placed.

**Route arguments**. A tile whose config sets `"route_args": true` (the tile
form's "Use the page's route arguments") runs its gather with the arguments of
the gather route page it is shown on: the route's path segments by name, and
the gather arguments the route maps them to (a tag slug resolved to the tag's
id, an account name to the account's id). Placed on `/trips/{year}/{month}`, a
tile whose gather filters on `{"url_arg": "month"}` lists that month's rows.
On a page that is no gather route there are no route arguments, so the tile
runs as one without the setting, and every `url_arg` filter is unconstrained.
Off by default. The arguments reach the tile through
`TileRenderContext::route_args`, which `inject_site_context_for` reads back
from the `route_args` the gather route put in the page context.

**The item in view**. On an item page the tile also knows which item
the page shows, so a filter can name it. `"value": "current_item"` is that
item's id, and `"value": "current_item.fields.tags"` (or
`{"current_item_field": "tags"}`) is the value of its `tags` field. A list
field such as a category reference's tag ids works with `has_any_tag`;
`has_tag` and `has_tag_or_descendants` take it only when it holds exactly one
tag, and otherwise return no rows. One
tile placed once then serves every item page. "Other articles" is
`{"field": "id", "operator": "not_equals", "value": "current_item"}`.
"Related recipes" is that filter plus `{"field": "fields.tags", "operator":
"has_any_tag", "value": "current_item.fields.tags"}`. A gather that names the
current item never runs unconstrained. On a page with no item the tile is left
off the page. When the item has no value in the named field, the gather returns
no rows. The item reaches the tile through `TileRenderContext::current_item`,
which `inject_site_context_for` reads back from the `item` the item route put
in the page context. Neither tiles nor gather results are cached, so one
item's list cannot be served on another item's page.

The template gets `tile`, `rows` (each item row has `title` and `url`, its
alias when it has one), `empty_text` and `more_url`, the gather's own page
(its canonical URL, else its first route without arguments, else
`/gather/{query_id}`).
For a gather that names the item in view, `more_url` is empty and the default
template draws no "More" link: the gather's own page shows no item, so it
would list nothing.

A tile with nothing it may show is left off the page, not drawn empty: when
the viewer may not run the gather, silently; when the gather does not exist,
the config is invalid or the query fails, with a warning naming the tile.

### Search Form Tile

**A search form tile** (`tile_type: search_form`) is the site's own
search box, built through the forms pipeline the same way the search page's
own box is (`routes::search::search_form`, `admin_form::render_as`): a GET
form that carries no CSRF token and saves nothing, so it needs no stored HTML
and no text format at all. Its config is `label` and `placeholder`, the
field's visible label and placeholder text, "Search" and "Search…" when
either is blank or only spaces. Its `action` carries the viewer's language prefix
(`i18n::request_language_prefix`), so a page read at `/it/...` posts to
`/it/search`, not `/search`. Its form, field and button ids come from the
tile's id (`search-form-{id}`, `search-form-{id}-q`, `search-form-{id}-op`;
the names stay `q` and `op`), so two of these tiles on one page never share
an id. It renders nothing on the
search page itself, which already shows the same form (the same rule
`user_login` tiles follow for the login page).

This is the tile a site should use instead of pasting a search form's raw
HTML into a `custom_html` tile. Every text format's sanitizer strips a form;
`full_html` keeps a plain GET one (see `UPGRADING.md`), so migrated content
still renders, but a new search box has no reason to go through HTML at all.

### Language Switcher Tile

**A language switcher tile** (`tile_type: language_switcher`) links to this
same page in each language, the one being read marked, or to that language's
front page when the page has no translation there. Languages belong to the
whole network, so a site chooses the ones its switcher shows with
`languages` in the tile's config, a list of language codes:

```yaml
config:
  languages:
  - en
  - it
```

- The links keep the network's order, whatever order the list has.
- The language being read is always shown, even if it was not chosen.
- With no `languages`, or an empty list, every language is shown. `und` ("no
  language") never is, unless the page itself is read in it.
- A chosen language the network does not have is left out.
- When one language is left, the tile is not drawn.

The tile form has a checkbox for each language, and none ticked means every
one; saving it that way stores an empty list, which says an owner chose. The
form needs `administer site`, so on a hosted network a network administrator
opens it; a site's owner role does not. A
theme's `[[tiles]]`, `config import` and `trovato import` take the same config
and refuse a `languages` that is not a list of language codes. The setting
changes only this tile: addresses, `hreflang`, the sitemap and language
negotiation still cover every language of the network.

### Item Template Variables

An item page (`/item/{id}`, and every alias of one) renders its `item--{type}`
template with the item and, beside it, the things its fields point at, already
resolved. A template never needs a route of its own to turn a stored uuid into
a link.

| Variable | Shape | Filled from |
|---|---|---|
| `item` | the item: `id`, `title`, `type`, `fields`, `status`, `created`, and the rest | the row |
| `children` | the rendered field HTML and plugin render output | the field pipeline |
| `referenced_items` | `{field_name: [{id, title, type, url, files: [{id, url, path, filename, mime, size, alt}], image, caption, credit}]}` | `RecordReference` fields: the items the viewer may view, each with its own files the viewer may be served. `image` is the first of them that is an image, or null; `caption` is filtered HTML and `credit` plain text, each null when empty |
| `referenced_files` | `{field_name: [{id, url, path, filename, mime, size, alt}]}` | `File` fields: the files the viewer may be served. `url` is the file's `/files/{path}` address; there is no download route by id. A `Media` field is here too: `id` is then the media item's, `file_id` its file's, with `name`, `type` and `source` beside them; a remote video has a `url` and no `path`, `filename` or `mime` |
| `referenced_tags` | `{field_name: [{id, label, slug, url, ancestors: [{id, label, slug, url}]}]}` | `CategoryReference` fields: the tags, each with its ancestors root first |
| `reverse_references` | `{type_name: [{id, title}]}` | items whose `RecordReference` fields point at this one |

Each list keeps the field's order and leaves out a value that names nothing (a
deleted file, a deleted tag) or that the viewer may not see. A field with
nothing to show has no key, so `{% if referenced_tags.field_topics %}` is the
test.

A file of a referenced item goes through the same lookup and the same rule
as a file of the page itself: the rule `/files/{path}` applies to every file.
A file the viewer may not be served is left out of `files`, and a referenced
item the viewer may not view is left out altogether, files and all. The
`alt` of a referenced item's file is the referenced item's `field_alt_text`
(what a media item's editors write), else the alt text on the file record,
else the referenced item's title. `url` is the referenced item's
`/item/{id}` page, or null for one that is not content, such as a media item,
which has no page. The page loads every item its reference fields name in one
statement (none when they are cached) and decides access for all of them as
one batch: the stages are read once when more than one item is off Live, and
the group facts in at most one query. Every file of the page and of those
items then resolves in one lookup. The number of database statements does not
grow with the number of references; `page_with_media_references` in the
performance tests pins it for one and for ten published media items. A file
record keeps no width or height, so an entry carries neither.

`path` is the file's place in the file store. `image_style_url(file=f,
style="thumbnail")` turns a file entry into the address of its derivative in
that image style, `/files/styles/thumbnail/{path}`, and gives the file's own
`url` back when no style is named or the file is not an image. It builds the
address from the entry alone and costs no query. The style route checks
access against the original on every request and makes the derivative on the
first one, and a style named `w` and a width (`w800`) needs no configuration.
The image styles plugin must be enabled for the address to serve.

The stock theme renders a `RecordReference` field through
`elements/field--record-reference.html` (or
`elements/field--record-reference--{field_name}.html` when a theme has one):
each file of the item, an image as an `<img>` with its alt text and
`loading="lazy"`, in the image style the field's `settings.image_style` names,
else the original, and any other file as a link named by its filename; an
item with no file the viewer may be served as a link to its page. A media image a site shows by hand:

```html
{% for media in referenced_items.field_media | default(value=[]) %}
  {% if media.image %}
  <img src="{{ image_style_url(file=media.image, style="w800") }}" alt="{{ media.image.alt }}" loading="lazy">
  {% endif %}
{% endfor %}
```

A tag's `url` is the path of the gather route that lists its category: the
route in a query's `display.routes` whose one parameter maps its path segment
through `tag_category`, with the tag's slug in place of the segment
(`/topics/{slug}` gives `/topics/rust`). It is null for a tag without a slug,
or in a category no route lists. A tag of an owned vocabulary the viewer may
not read is left out, by the rule every category read applies
(`content::owned_vocabulary::visible_terms`). The whole map costs two queries,
one for the tags and one recursive query for all their ancestors, however many
tags the item holds or how deep they sit, plus the vocabulary visibility
decision.

Topic pills, each with a breadcrumb of its ancestors, and the conference's
programme PDF:

```html
{% if referenced_tags.field_topics %}
<ul class="topics">
  {% for topic in referenced_tags.field_topics %}
  <li class="topic">
    <nav class="topic__trail" aria-label="{{ topic.label }}">
      {% for parent in topic.ancestors %}
        {% if parent.url %}<a href="{{ parent.url }}">{{ parent.label }}</a>{% else %}{{ parent.label }}{% endif %} &rsaquo;
      {% endfor %}
    </nav>
    {% if topic.url %}<a class="pill" href="{{ topic.url }}">{{ topic.label }}</a>{% else %}<span class="pill">{{ topic.label }}</span>{% endif %}
  </li>
  {% endfor %}
</ul>
{% endif %}

{% for file in referenced_files.field_programme | default(value=[]) %}
<a href="{{ file.url }}" type="{{ file.mime }}">{{ file.filename }}</a>
{% endfor %}
```

### Language-Aware Menus

When the active language is not the default, every config menu is rewritten
before it reaches the template. A link whose target has a translation in that
language gets:

- its path prefixed with `/{lang}`, so the click stays in the language; and
- its title replaced by the translated item's title **when the link's title is the
  target's default-language title** and the viewer may see the target, the common
  case of a menu label mirroring a page title. A label somebody wrote by hand is
  theirs, and is left alone.

A link that is translated itself shows its own words, which win over the title of its
target ([Menus](menus.md#languages)).

A link whose target has no translation keeps its address: a prefixed address for a page
that does not exist in that language is a 404 offered as navigation.

### The Menu Cache

Menus render on every page, so they are cached. On a miss, one query reads every
menu link of the stage (an item of kind `menu_link`), with its words in the language,
and what the site says of the entries of plugins (`menu.settings`), one resolves every
link path's alias source, and for a non-default language one more reads the translated and
default titles of the pages and what decides who may see them. The
result is held in a `moka` cache with a five-minute TTL, keyed by stage and
language. A warm render runs no menu link, `url_alias` or `item_translation`
query; the per-viewer filter and the active flag are computed in memory.

Every in-process write that changes the answer clears it: menu link create,
update and delete (the model functions, so the admin screens and anything else
that calls them), URL alias create, update and delete, config storage saves and
deletes of menu links, aliases, items and item translations, item translation
save and delete, item update and delete (a label mirrors its target's title),
an item put into a group or taken out of one, and stage publish. `trovato config import` runs as its own process, so a running
server sees an import when the TTL runs out.


---

## The Form API

A form is a `Form` (`crates/kernel/src/form/types.rs`): an id, a unique build
id, an action, a method, a map of named `FormElement` values, and a CSRF token.
An element can hold child elements, so fieldsets and containers nest. The
Form API handles building, plugin alteration, validation, CSRF protection,
rendering and AJAX. Not every form goes through it: a few are still plain HTML,
such as the chat tile's message form (`chat_widget` in
`crates/kernel/src/services/tile.rs`), and a plugin served form is described
through the plugin's response and built by the kernel.

### Elements

`FormElement` carries a type, a title, a description, a default value, a
`required` flag, a weight, extra attributes, children and a disabled flag.
`ElementType` has these variants: `Textfield`, `Textarea`, `Select`,
`Checkbox`, `Checkboxes`, `Radio`, `Hidden`, `Password`, `File`, `Submit`,
`Fieldset`, `Markup`, `Container` (an AJAX target), `Input` (a number, email or
date input) and `Widget`. A widget is a scripted control, such as the block
editor, compound sections, file upload, record reference or page builder,
drawn by `form/widget--{name}.html` with the asset library it needs.

### Building a form

`FormService::build` finishes a form:

1. A POST form gets a fresh CSRF token. A GET form, such as a search box or a
   listing filter, gets no token and saves nothing.
2. `tap_form_alter` runs once for each plugin that exports it, in weight order.
   Each plugin receives the previous plugin's output, so two plugins altering
   one form compose. An empty or unparsable answer leaves the form as it was.
   A plugin cannot change the form's id, build id, token, method or associated
   inputs.
3. The form's rendered input list is taken after alteration and stored on the
   server with the form state. The submission builder writes those inputs and
   no others, so a posted request cannot widen what is saved.

Forms pass between kernel and plugin as full JSON, which is the one place the
plugin interface sends a whole structure. Form alteration restructures nested
objects, which handle based access cannot express, and forms are built far less
often than items are viewed.

### Form state

The state of a built form is a `FormState`: the ids, current values, step,
extra data (such as how many values a multi value field shows), the user the
form was built for, the item or type an item form belongs to, and the rendered
input list. It is stored as JSON in `form_state_cache`:

| Column | Type |
|---|---|
| `form_build_id` | `VARCHAR(64)`, primary key |
| `form_id` | `VARCHAR(128)` |
| `state` | `JSONB` |
| `created`, `updated` | `BIGINT` unix times |

State is held in the database because the plugins that alter and validate a
form keep no state between calls, and an AJAX request must find the form as it
was built. `recall` returns state only to the user it was built for. A cron task
deletes entries not updated for six hours.

### Submission

`FormService::process` checks a post:

1. The CSRF token must verify. Tokens are single use, tied to the session and
   valid for an hour.
2. The saved state must exist for this user. If it does not, the form is
   reported as expired.
3. The caller's own validation runs, which for an item form is the submission
   builder. Then `tap_form_validate` runs for every plugin. All errors are
   collected, each either for the whole form or for one field.
4. If nothing failed, the caller saves. Only after the save does the caller
   call `FormService::submitted`, which dispatches `tap_form_submit`. A plugin
   therefore never hears of a submission the save refused.

### The AJAX flow

`POST /system/ajax` takes a JSON request with the form build id, a trigger and
the current values.

1. The request must carry the form's AJAX token in `X-CSRF-Token`. That token
   is separate from the form's own, because tokens are single use and an AJAX
   call must not spend the one the form submits with. Each response returns the
   next token in the same header.
2. The kernel recalls the form state, checks that the user may still open the
   form (edit access to the item, or the type's create permission), and answers
   403 otherwise.
3. A trigger named `add_{field}` builds the next value of a multi value field
   that the form rendered as editable. Any other trigger goes to
   `tap_form_ajax`, with database access, so a plugin can read its tables.
4. The state is saved again and the response is a list of commands, in
   `AjaxCommand`: replace, append, prepend or remove an element, set or remove
   a class or attribute, update values, focus, alert, redirect, or invoke a
   named client callback.

### Rendering

`ThemeEngine::render_form_with_errors` draws a form through the element
templates. A field level error reaches the element's template as `field_error`,
so a template can set `aria-describedby` and `aria-invalid`. A form whose
action is under `/admin` renders through `admin/form/*.html`, which use the
same macros as the hand written admin forms so the two cannot differ.

---

## Not Built Yet

The tap contract also declares `tap_theme` and `tap_preprocess_item`, which
would let a plugin add template variables. The kernel does not dispatch either
one. ROADMAP.md records them in its plugin served routes entry, and
`crates/wit/kernel.wit` gives the reason. Today a plugin adds to a page through its
`tap_item_view` output, through tiles, or through a gather.
