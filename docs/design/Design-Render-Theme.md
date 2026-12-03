# Trovato Design: Render Tree & Forms

*Sections 5, 10 of the v2.1 Design Document*

---

## 5. The Render Tree (Theming Layer)

### Why No Opaque Strings

Letting a plugin return arbitrary HTML is risky: storing `field_body` with a `"format"` key but never filtering it means every item body is a stored XSS vector.

The solution: plugins **must** return Render Elements (JSON), not HTML strings. The Kernel assembles these into a tree, runs `alter` taps, sanitizes based on text format, and then renders to HTML.

### The Render Element

```json
{
    "#type": "container",
    "#weight": 0,
    "#attributes": {"class": ["item", "article"]},
    "title": {
        "#type": "markup",
        "#tag": "h2",
        "#value": "My Article"
    },
    "body": {
        "#type": "markup",
        "#value": "<p>User content...</p>",
        "#format": "filtered_html"
    }
}
```

### The Render Pipeline

1. **Build:** `tap_item_view` returns the JSON Render Element structure.
2. **Alter:** `tap_item_view_alter` allows other plugins to modify the JSON (e.g., add a class, remove a field, inject new elements). Plugins return additions/modifications, not a replacement of the entire tree — this prevents clobber bugs where one plugin overwrites another's changes.
3. **Sanitize:** The Kernel checks `#format`. If present (e.g., `filtered_html`), it runs the text through the security pipeline. The `TextFormat` system supports configurable filter chains: strip `<script>` tags, whitelist allowed HTML elements, convert URLs to links, etc. Text without a `#format` key is treated as plain text and HTML-escaped.
4. **Render:** The Kernel maps `#type` to a Tera template (e.g., `container` → `container.html`, `markup` → inline rendering) and produces final HTML.

### Template Resolution

We use Tera (a Jinja2-style Rust template engine) with a layered resolution strategy:

```rust
pub struct ThemeEngine {
    tera: tera::Tera,
    suggestion_cache: DashMap<String, String>,
}

impl ThemeEngine {
    pub fn resolve_template(
        &self, suggestions: &[String],
    ) -> String {
        for suggestion in suggestions {
            if self.tera.get_template(suggestion).is_ok() {
                return suggestion.clone();
            }
        }
        suggestions.last().unwrap().clone()
    }

    pub fn render_item(
        &self, item: &Item,
        context: &mut tera::Context,
    ) -> Result<String, ThemeError> {
        let suggestions = vec![
            format!("item--{}--{}.html",
                    item.r#type, item.id),
            format!("item--{}.html", item.r#type),
            "item.html".to_string(),
        ];
        let template =
            self.resolve_template(&suggestions);
        self.tera.render(&template, context)
            .map_err(ThemeError::from)
    }
}
```

### Preprocess Taps

Plugins can implement `tap_preprocess_item`. This tap receives the context variables (title, content, etc.) and returns a JSON object of additional template variables. It cannot mutate the HTML directly, only the variables passed to the template.

### Render Elements for Small Fragments

For small reusable output fragments (pagers, tables, status messages), we use Tera macros and a render element system. Each type has a default Tera macro. Themes override by providing their own macro with the same name.

### Template Directory Structure

```
templates/
  base.html
  page.html
  item.html
  item--article.html
  views/
    gather-view.html
    gather-view--frontpage.html
    gather-row.html
  macros/
    elements.html
  themes/
    mytheme/
      page.html
      macros/
        elements.html
```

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
already carry one. Inserting them unconditionally used to mean the order of two
lines decided whether a translated page announced itself correctly.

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
| `viewer.roles` | The names of the viewer's roles, sorted: `anonymous user` for a visitor; every assigned role plus `authenticated user` for a member. |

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

`user_authenticated`, `user_can_access_admin` and `csrf_token` are still there,
unchanged, beside one more page template key:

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
`item.author_id`. The shipped `elements/item.html` and `elements/item--blog.html`
print it:

| Key | What it holds |
|---|---|
| `author.name` | The name shown for the author: their display name when they set one, else their account name (`users.name`). A deleted account's content is reattributed to the kernel's anonymous sentinel account, which has its own row and its own name; an id matching no user row at all gets the kernel's anonymous display name. Never empty. |
| `author.url` | `/user/{id}`, present only when this viewer holds `access user profiles`. Absent — not an empty string — otherwise, and always absent for the anonymous sentinel: there is no profile to send a visitor to. |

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
[`UrlAlias::canonical_urls_for_ids`], once for the whole page of rows or
results, never one lookup per row. A theme must link `row.url` or
`result.url` and never build `/item/{id}` itself: that address works, but it
throws away the friendly one the site actually wants shown, and it leaves the
language prefix for the template to get wrong. `id` stays on the row too, for
a theme that needs it for something other than the link.

### Gather Rows Carry Their Files

An item row a gather returns carries `files` when one of its `File` fields
names a file it may show, shaped like the item page's `referenced_files`:
`{field_name: [{id, url, filename, mime, alt}]}`, so a teaser list prints an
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

An item template gets two strings of rendered HTML:

- `children`: the generic field dump, followed by every plugin's `tap_item_view`
  output. Unchanged; a template that prints only `children` prints what it always
  did.
- `plugin_output`: the plugin output alone, the same string `children` ends with.

A theme that lays out its own fields prints `plugin_output` and not `children`,
and keeps every plugin's contribution (a series navigation, a CFP badge, JSON-LD)
without printing each field twice. Both are kernel-rendered and already
sanitized, so both are printed with `| safe` and a `{# SAFE: ... #}` comment.

A text field's format, stored beside it as `<name>_format`, is part of that field
and is not printed as a field of its own when the type declares `<name>` as text.

### The Comment Thread in the Render Context

`routes::comment::render_thread` builds `elements/comments.html`'s context; the
reply, edit and delete pages (`comment-page.html`) build the same shape for one
comment through `comment_for_page`. Each comment in `comments` (and the single
`comment` the other pages carry) is:

| Key | What it holds |
|---|---|
| `comment.id` | The comment's id. |
| `comment.depth` | Thread depth, for indentation; absent on the single-comment pages. |
| `comment.created` | Unix timestamp. |
| `comment.author_name` | The name shown for the author: their display name when they set one, else their account name, or absent for one the kernel could not look up. |
| `comment.subject` | The comment's optional plain text subject, or absent when it has none. It is user input and is never passed through a text format, so it is printed with autoescape on (`{{ comment.subject }}`), never `| safe` — the one field here that is the exception `body_html` already is for the opposite reason. |
| `comment.body_html` | The body, already rendered and sanitized by its text format. Printed with `| safe`. |
| `comment.can_edit` / `comment.can_delete` | Whether an Edit/Delete link should be shown; absent on the single-comment pages. |

```jinja
{% if comment.subject %}<h3 class="comment__subject">{{ comment.subject }}</h3>{% endif %}
```

### Menus in the Render Context

Every config menu reaches templates, by name, as a tree:

| Variable | What it holds |
|---|---|
| `menus_by_name` | Menu name to the menu's links as a tree. Each link is `{title, path, active, children}`, weight ordered, filtered for the viewer, localized. Every menu the stage has is present, empty when the viewer may follow none of its links. |
| `menus_by_parent` | Parent path to the plugin entries registered under it that this viewer may see, as trees of the same shape. `menus_by_parent["/user"]` is the account menu. |
| `menus_tree` | The plugin root entries as a tree of the same shape. |
| `main_menu`, `footer_menu`, `main_menu_owned`, `menus` | Unchanged: the `main` and `footer` menus flat, whether a `main` menu exists, and the plugin root entries flat. |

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
`elements/tile--menu--{machine_name}.html`. Tile rendering takes one
`TileRenderContext` (the viewer, the language, the role names tile visibility
matches, and the menus already built), so a tile never reloads what the page
has.

**Tile visibility** (`Tile::is_visible`) combines `paths`/`paths_exclude`,
`roles` and `audience` rules in a tile's `visibility` JSON; a tile with none of
these, or `{}`, is visible to everyone. `audience` (`"anonymous"` or
`"authenticated"`) is the login-tile case — shown only to a signed-out visitor,
or only to a signed-in one — decided from the viewer's actual signed-in state,
not from `user_roles`: every viewer, signed in or not, can carry the
`anonymous user` role there (`routes::helpers::inject_site_context` seeds it
unconditionally, then adds `authenticated user` and `administrator` as they
apply), so a role rule alone cannot mean "anonymous only". The tile admin form
exposes `audience` as a "Show to" field, merged into the tile's stored
`visibility` so an existing `paths` or `roles` rule (set through `config
import`, which the form has no control for) survives an edit.

`item_types` (`["article", "recipe"]`) shows a tile only on a page showing an
item of one of those types (B186). A page showing no item never matches, and an empty list is no rule. The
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
pager, no exposed filters and no URL arguments; a gather that needs them is
better linked than placed.

**The item in view** (B186). On an item page the tile also knows which item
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

**A search form tile** (`tile_type: search_form`, B343) is the site's own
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

### Item Template Variables

An item page (`/item/{id}`, and every alias of one) renders its `item--{type}`
template with the item and, beside it, the things its fields point at, already
resolved. A template never needs a route of its own to turn a stored uuid into
a link.

| Variable | Shape | Filled from |
|---|---|---|
| `item` | the item: `id`, `title`, `type`, `fields`, `status`, `created`, … | the row |
| `children` | the rendered field HTML and plugin render output | the field pipeline |
| `referenced_items` | `{field_name: [{id, title, type}]}` | `RecordReference` fields: the items the viewer may view |
| `referenced_files` | `{field_name: [{id, url, filename, mime, alt}]}` | `File` fields: the files the viewer may be served. `url` is the file's `/files/{path}` address; there is no download route by id |
| `referenced_tags` | `{field_name: [{id, label, slug, url, ancestors: [{id, label, slug, url}]}]}` | `CategoryReference` fields: the tags, each with its ancestors root first |
| `reverse_references` | `{type_name: [{id, title}]}` | items whose `RecordReference` fields point at this one |

Each list keeps the field's order and leaves out a value that names nothing (a
deleted file, a deleted tag) or that the viewer may not see. A field with
nothing to show has no key, so `{% if referenced_tags.field_topics %}` is the
test.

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
  target's default-language title** — the common case of a menu label mirroring a
  page title. A label somebody wrote by hand is theirs, and is left alone.

A link whose target has no translation is untouched, address and label both. A
translated label on an untranslated page is a promise the click breaks, and a
prefixed address for a page that does not exist in that language is a 404 offered
as navigation.

### The Menu Cache (B62)

Menus render on every page, so they are cached. On a miss, one query reads every
`menu_link` row of the stage, one resolves every link path's alias source, and
for a non-default language one more reads the translated and default titles. The
result is held in a `moka` cache with a five-minute TTL, keyed by stage and
language. A warm render runs no `menu_link`, `url_alias` or `item_translation`
query; the per-viewer filter and the active flag are computed in memory.

Every in-process write that changes the answer clears it: menu link create,
update and delete (the model functions, so the admin screens and anything else
that calls them), URL alias create, update and delete, config storage saves and
deletes of menu links, aliases, items and item translations, item translation
save and delete, item update and delete (a label mirrors its target's title),
and stage publish. `trovato config import` runs as its own process, so a running
server sees an import when the TTL runs out.

### What This Doesn't Cover

The theme layer is deliberately simple. Omitted: render arrays with `#weight` ordering (elements are sorted by `#weight` in the Render Tree, but the ordering algorithm is not specified), theme registry caching (Tera compiles at load time), theme inheritance chains (use Tera's `extends` directly), CSS/JS aggregation.

---

## 10. The Form API

A form built with the Form API is defined as a `Form` struct whose elements are a map of names to `FormElement` values, which can themselves hold child elements, and the Form API handles rendering, validation, submission, CSRF protection, and multi-step state. Not every form goes through it: a few are still written as HTML, such as the chat tile's message form (`chat_widget` in `crates/kernel/src/services/tile.rs`), and a plugin may return its own HTML.

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Form {
    pub form_id: String,
    pub action: String,
    pub method: String,
    pub elements: BTreeMap<String, FormElement>,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormElement {
    pub element_type: ElementType,
    pub title: Option<String>,
    pub description: Option<String>,
    pub default_value: Option<serde_json::Value>,
    pub required: bool,
    pub weight: i32,
    pub children: BTreeMap<String, FormElement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ElementType {
    Textfield { max_length: Option<usize> },
    Textarea { rows: u32 },
    Select { options: Vec<(String, String)>, multiple: bool },
    Checkbox,
    Checkboxes { options: Vec<(String, String)> },
    Radio { options: Vec<(String, String)> },
    Hidden, Password, File,
    Submit { value: String },
    Fieldset { collapsible: bool, collapsed: bool },
    Markup { value: String },
}
```

### Form State Cache

To support multi-step forms and AJAX (e.g., "Add another item") without keeping state in the stateless WASM plugin, we store form state in Postgres.

```sql
CREATE TABLE form_state_cache (
    form_build_id VARCHAR(64) PRIMARY KEY,
    state JSONB NOT NULL,
    updated BIGINT NOT NULL
);
```

### Form Processing Pipeline

> **Note:** The form processing pipeline passes forms as full JSON to plugins (`tap_form_alter`, `tap_form_validate`, `tap_form_submit`). This is an intentional use of **Mode 2 (Full Serialization)** — form structures are complex nested objects that plugins routinely need to restructure (add fields, reorder elements, inject validation). Handle-based access is not practical for form alter taps. This is acceptable because form builds are infrequent compared to item views.

```rust
pub async fn process_form_submission(
    state: &mut AppState, form_id: &str,
    submitted_values: &HashMap<String, String>,
    session: &Session,
) -> Result<FormResult, FormError> {
    // 1. CSRF check
    let token = submitted_values.get("form_token")
        .ok_or(FormError::MissingToken)?;
    if !verify_csrf_token(session, token) {
        return Err(FormError::InvalidToken);
    }

    // 2. Rebuild the form definition
    let form = build_form(state, form_id).await?;

    // 3. tap_form_alter
    let form_json = serde_json::to_string(&form)?;
    let mut altered_form = form;
    for result in state.plugin_registry
        .invoke_all("tap_form_alter", &form_json)
    {
        if let Ok(modified) = result {
            altered_form = serde_json::from_str(&modified)?;
        }
    }

    // 4. Validate
    let mut errors: Vec<FormError> = Vec::new();
    for (name, element) in &altered_form.elements {
        if element.required {
            let value = submitted_values.get(name)
                .map(|s| s.as_str()).unwrap_or("");
            if value.is_empty() {
                errors.push(FormError::FieldRequired(name.clone()));
            }
        }
    }

    if errors.is_empty() {
        let payload = serde_json::json!({
            "form_id": form_id,
            "values": submitted_values
        });
        for result in state.plugin_registry.invoke_all(
            "tap_form_validate",
            &serde_json::to_string(&payload)?,
        ) {
            if let Ok(r) = result {
                let parsed: serde_json::Value = serde_json::from_str(&r)?;
                if let Some(errs) = parsed.get("errors").and_then(|e| e.as_array()) {
                    for err in errs {
                        if let Some(msg) = err.as_str() {
                            errors.push(FormError::ValidationError(msg.to_string()));
                        }
                    }
                }
            }
        }
    }

    if !errors.is_empty() {
        return Err(FormError::Multiple(errors));
    }

    // 5. Submit
    let payload = serde_json::json!({
        "form_id": form_id,
        "values": submitted_values
    });
    state.plugin_registry.invoke_all(
        "tap_form_submit",
        &serde_json::to_string(&payload)?,
    );

    Ok(FormResult::Redirect("/".to_string()))
}
```

### The AJAX Flow

1. User clicks "Add Item".
2. JS sends POST to `/system/ajax`.
3. Kernel loads form state from DB using `form_build_id`.
4. Kernel invokes `tap_form_alter` (WASM) to modify the form structure.
5. Kernel renders only the changed element via the Render Tree.
6. Returns HTML fragment to client.

---

