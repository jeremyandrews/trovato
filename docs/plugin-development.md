# Trovato Plugin Development Guide

This guide covers everything you need to know to develop plugins for Trovato CMS.
For the signatures on one page (taps, host calls, field types, builders), see
[plugin-quick-reference.md](plugin-quick-reference.md).

## Table of Contents

1. [Quick Start](#quick-start)
2. [Plugin Structure](#plugin-structure)
3. [The Tap System](#the-tap-system)
4. [Content Types and Fields](#content-types-and-fields)
5. [Rendering Output](#rendering-output)
6. [Host Functions](#host-functions)
7. [Access Control](#access-control)
8. [Menus and Permissions](#menus-and-permissions)
9. [Database Operations](#database-operations)
10. [Caching](#caching)
11. [Inter-Plugin Communication](#inter-plugin-communication)
11b. [Providing a backend: provider slots](#providing-a-backend-provider-slots)
12. [Letting an assistant configure your plugin](#letting-an-assistant-configure-your-plugin)
13. [Owned vocabularies](#owned-vocabularies)
14. [Page builder components](#page-builder-components)
15. [Testing](#testing)
16. [Deployment](#deployment)
17. [Best Practices](#best-practices)
18. [Money](#money)

---

## Quick Start

### Prerequisites

- Rust toolchain with `wasm32-wasip1` target
- Running Trovato kernel with PostgreSQL and Redis

Install the WASM target:

```bash
rustup target add wasm32-wasip1
```

### Create a New Plugin

1. Create the plugin directory:

```bash
mkdir -p plugins/my_plugin/src
```

2. Create `plugins/my_plugin/Cargo.toml`:

```toml
[package]
name = "my_plugin"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
trovato-sdk = { path = "../../crates/plugin-sdk" }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

3. Create `plugins/my_plugin/my_plugin.info.toml`:

```toml
name = "my_plugin"
description = "My first Trovato plugin"
version = "0.1.0"

[taps]
implements = ["tap_item_info"]
weight = 0
```

4. Create `plugins/my_plugin/src/lib.rs`:

```rust
use trovato_sdk::prelude::*;

#[plugin_tap]
fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![
        ContentTypeDefinition {
            machine_name: "my_type".to_string(),
            label: "My Content Type".to_string(),
            description: "A custom content type".to_string(),
            title_label: None,
            fields: vec![
                FieldDefinition::new("body", FieldType::TextLong)
                    .label("Body")
                    .required(),
            ],
        }
    ]
}
```

5. Add `"plugins/my_plugin"` to `members` in the root `Cargo.toml` (the
   workspace lists its members one by one, so `-p my_plugin` fails until you
   do), then build the plugin:

```bash
cargo build -p my_plugin --target wasm32-wasip1 --release
cp target/wasm32-wasip1/release/my_plugin.wasm plugins/my_plugin/
```

6. Restart the kernel to load your plugin.

---

## Plugin Structure

### Directory Layout

```
plugins/my_plugin/
├── Cargo.toml           # Rust package configuration
├── my_plugin.info.toml  # Plugin metadata and tap declarations
├── my_plugin.wasm       # Compiled WASM binary (generated)
└── src/
    └── lib.rs           # Plugin source code
```

### Plugin Metadata (`.info.toml`)

Every plugin requires an info file declaring its metadata and capabilities:

```toml
name = "blog"
description = "Provides a blog content type with tags"
version = "1.0.0"
dependencies = ["trovato_categories"]  # Optional: plugins that must load first

[taps]
implements = [
    "tap_item_info",
    "tap_item_view",
    "tap_item_access",
    "tap_menu",
    "tap_perm",
]
weight = 0  # Lower weight = earlier execution

[capabilities]
host_interfaces = ["logging"]  # Absent table: no host interface at all
```

| Field | Required | Description |
|-------|----------|-------------|
| `name` | Yes | Machine name (lowercase, matches directory) |
| `description` | Yes | Human-readable description |
| `version` | Yes | Semantic version (e.g., "1.0.0") |
| `dependencies` | No | Array of required plugin names |
| `[taps].implements` | Yes | Array of tap function names |
| `[taps].weight` | No | Execution order (default: 0) |
| `[migrations].files` | No | Array of SQL migration file paths |
| `[migrations].depends_on` | No | Plugin names whose migrations run first |
| `[capabilities]` | No | What the plugin may reach: host interfaces, tables, `raw_sql` and the background grants. Absent means nothing. See [plugin-capabilities.md](plugin-capabilities.md) |
| `[config].tables` | No | The plugin's own tables that hold site configuration, carried by `config export` and `config import` (API 0.105). See [Configuration Tables](#configuration-tables) |
| `[config].secret_columns` | No | Per config table, the columns that hold a secret, a password, a token, a key or a hash of one; never exported (API 0.105). See [Secret Columns](#secret-columns) |
| `[config.settings.<key>]` | No | One setting an operator sets on this plugin's own admin screen, declared through the shared settings schema and stored under `plugin.{plugin}.{key}` (API 0.107). See [Settings](#settings) |
| `[[config.settings_constraints]]`, `[config].settings_summary` | No | Rules between the declared settings, and the sentence shown above Save. See [Settings](#settings) |

### Plugin names

A plugin's name is its identity: its status, its migrations, its settings, its
permissions and its queue jobs are kept under it. So a name belongs to one
plugin, and a plugin whose name breaks a rule below **does not load**. Nothing
else stops: the server starts, the other plugins run, and what the plugin stored
stays. **Plugins** (`/admin/plugins`), `trovato plugin list` and the log say why.

- The name is 2 to 40 lowercase letters, digits and underscores, starting with a
  letter: `[a-z][a-z0-9_]{1,39}`.
- The directory is called `<name>`, the manifest in it `<name>.info.toml`, and the
  manifest says `name = "<name>"`. Case counts, on every file system.
- It is not a name the kernel uses for itself: `kernel`, `core`, `system`, `admin`,
  `trovato`, `translate`, `api`, `cron`, `file`, `files`, `health`, `install`,
  `oauth`, `search`, `static`, `user`, `config`, `content`, `network`, `people`,
  `reports`, `structure`, `v1`, or anything that starts with `_` or
  `kernel_`. No setting allows one.
- It does not start with `trovato_` or `test_`, and is not `ritrovo_importer`,
  unless the plugin is in the **first** directory of `PLUGINS_DIR`, the one with
  the plugins that ship with Trovato. The kernel gives several of those names a
  table, a path or a feature that no other plugin has.
- No other directory on `PLUGINS_DIR` has a manifest with that name, also not a
  backup copy. When two do, neither loads.

An operator who means to replace a shipped plugin, or to run a copy with such a
name from another directory, lists the name in `PLUGIN_OVERRIDES`, comma
separated. The plugin then loads from there, and of two copies the later
directory on `PLUGINS_DIR` wins. The setting is the operator's word that this
code may act as that plugin, with everything the kernel gives the name.

```sh
PLUGINS_DIR=/app/plugins:/srv/site-plugins
PLUGIN_OVERRIDES=trovato_blog
```

A link to a directory counts where the link is, not where it points. A directory
that the path reaches twice under one name is one plugin.

`trovato plugin check` applies the rules to `PLUGINS_DIR` and `PLUGIN_OVERRIDES`
without a database, prints each plugin that would not load, and fails when there
is one.

### Configuration Tables

A table your migrations create that holds site configuration (a list of
redirects, image styles, API clients) should travel with the site's other
configuration. Name it under `[config]`:

```toml
[config]
tables = ["redirect"]
```

`trovato config export` then writes each row as `redirect.<primary key>.yml`,
a map of column to value, after the kernel's own config entities, and
`trovato config import` upserts the rows by primary key, in the order the
plugins' migrations run. A row whose other unique key (a `name`, say) is held
under a different primary key, as a row your migration seeded with a random id
would be, takes that row over. Import refuses a row whose plugin would not be
enabled, that names a column the table lacks, or whose value does not fit its
column, before it writes anything.

Name only configuration: not content, not a log, a queue, a cache or anything
else that changes while the site runs. The table must be one your migrations
create and the table needs a primary key. Whether the plugin is enabled travels
too, as `plugin_status.<name>.yml`.

### Secret Columns

A config set is meant to be committed to a repository, so it never carries a
secret. Name every column of a config table that holds a secret, a password, a
token, an API or signing key, or a hash of one:

```toml
[config]
tables = ["webhook"]
secret_columns = { webhook = ["secret"] }
```

Export writes such a column as `env:TROVATO_SECRET_<TABLE>_<PK>_<COLUMN>` (upper
case, every other character `_`), or leaves it out when it is empty. Import
keeps the value the target row already holds; failing that it reads the named
variable from its environment; failing that it refuses the row and writes
nothing. A file holding a value in the clear there is refused. A column whose
name ends in `_hash` stores an Argon2id hash in PHC form: its variable holds
the plaintext, which import hashes (verify it with `argon2`'s
`PasswordVerifier`, as the OAuth token endpoint does). A secret column holds
text.

A column whose name says it is a credential (`secret`, `password`, `api_key`,
`access_token`, ...) is treated as secret even if you forget to name it, and
export warns. Name it anyway: the declaration is the contract, the name check
is the backstop.

### Settings

A setting an operator sets rather than a developer, such as an API key or a
threshold, is stored by `host::variables_get` and `host::variables_set` under
`plugin.{your plugin}.{key}` in `site_config`. Declare it under
`[config.settings.<key>]` and it gets a screen,
`/admin/plugins/{your plugin}/settings`, with no other code. The declaration is
read by the kernel's shared settings schema, the one the page builder and the
display layer use, so a setting here means what the same kind means there:

```toml
[config]
settings_summary = "What this changes: where purge requests go."

[config.settings.turnstile_secret_key]
label = "Turnstile secret key"
type = "secret"
help = "The secret from the Cloudflare Turnstile dashboard."

[config.settings.timeout]
label = "Timeout"
type = "duration"
max = 30000
advanced = true
```

The screen lists the settings in the order you write them. The kinds a plugin
setting may use are:

| `type` | Keys it takes | Stored as |
|--------|---------------|-----------|
| `text` | `max_length` (default 255, or 8192 with `multiline`), `min_length`, `multiline` | A string |
| `integer` | `min`, `max`, `step` | A whole number |
| `number` | `min`, `max`, `integer` | A number |
| `boolean` | none | `true` or `false` |
| `select` | `options`, each `{ value, label }` | The chosen value |
| `url` | none | A relative URL, or an `http`, `https`, `mailto` or `tel` URL |
| `duration` | `min`, `max`, in milliseconds | Milliseconds; the screen shows seconds |
| `email` | none | One email address |
| `secret` | `max_length` (default 512) | A string, never shown |

Every setting also takes `label` (required), `help`, `default` and `required`,
and two keys only plugin settings have:

- `advanced = true` moves the setting into one closed group called "Advanced
  settings" after the others.
- `section = "Name"` draws settings that share a name in one group with that
  name as its legend, placed where the section first appears.

A plugin may declare at most 12 settings that are not `advanced`. Rules between
settings go in `[[config.settings_constraints]]` tables, each one of the schema's
existing rules: `requires`, `forces`, `excludes`, `min_le_max` and
`requires_one_of`. A broken rule is reported against the setting it constrains.
`[config] settings_summary` is one sentence shown above Save; it must start
with "What this changes:".

The parser refuses any other kind (an image or a reference, for example), an
unknown key, a key the kind does not use, a name outside `[a-z0-9_]`, a name
whose stored key `plugin.{your plugin}.{key}` is over 64 bytes, `min` greater
than `max`, a default outside its kind, a `default` on a `secret`, and a plugin
with more than 12 plain settings, naming the plugin and the setting.

The screen renders only what you declared, and reads and writes only
`plugin.{your plugin}.{key}` for those keys in one query: a posted key the
manifest does not name is refused and nothing is saved. A `secret` setting is
treated by `config export` and `config import` exactly as a manifest table's
`secret_columns` entry is: never exported in the clear. The screen never
renders its stored value, only "Set" or "Not set". Leaving its field blank on
save keeps the stored value; a "Clear" checkbox removes it. A boolean you
declare is stored the first time the screen is saved, so a plugin reading it
with `variables_get` sees the value the screen showed, not its own fallback. A
value your plugin stored itself with `variables_set` (always a string) is read
by the screen as the boolean or number it holds.

A `plugin.{your plugin}.{key}` your code reads or writes with no
`[config.settings]` entry for it is your own runtime state, such as a timer's
last fired time, and gets no screen: that is by design, the same reason there
is no generic `site_config` editor. Declare a setting
only for a value an operator is meant to change.

### SQL Migrations

Plugins can include SQL migrations that run at startup. Add a `[migrations]` section:

```toml
[migrations]
files = [
    "migrations/001_gather_queries.sql",
    "migrations/002_roles.sql",
]
```

**Execution ordering:** Kernel tables are created first, then plugin migrations run in dependency order (topological sort). This means your migrations can safely reference kernel tables (`item`, `gather_query`, `url_alias`, `roles`, `role_permissions`).

**Forward-only:** Migrations have no rollback mechanism. Each file runs exactly once, tracked in the `plugin_migration` table. Use idempotent SQL patterns (`ON CONFLICT ... DO UPDATE/DO NOTHING`) so migrations are safe to re-run if the tracking state is lost.

**An index on a table that already has rows:** the pending files of a plugin run in one transaction, and a plain `CREATE INDEX` there blocks every write to the table while it is built. Give the index a file of its own whose first line is `-- no-transaction` and whose only statement is `CREATE INDEX CONCURRENTLY <name> ON ...`, without `IF NOT EXISTS`. The files before it are committed first, and it runs with no time limit. A build that is interrupted leaves an invalid index, and the next run stops with an error that prints the command that clears it: run that, then migrate again. A valid index of that name counts as built.

**Gather query field references:** Filter and sort field paths (e.g., `"fields.display_name"`) are not validated against content type definitions at registration time. Double-check that field names in your gather query JSON match the `field_name` values in your `tap_item_info` definitions — a typo will silently produce NULL comparisons at query time.

### Lightweight record types

A plugin can expose one of its own tables (or a view over them) to gathers
without making its rows items, by declaring a record type in its manifest:

```toml
[[record_types]]
name = "ng_device_state"
table = "ng_device_state_view"
id_column = "id"
title_column = "hostname"
created_column = "first_seen"
changed_column = "last_seen"
published_column = "visible"   # optional; without it every row is published

[record_types.fields]
mac = "mac_address"            # a column
vendor = "fields.vendor"       # a key of a `fields` JSONB column
```

Only declared fields ever leave the kernel. A row of a record gather holds
the columns the declaration names (`id_column`, `title_column`,
`created_column`, `changed_column`, and `author_column` and `published_column`
when declared) and the targets of the `[record_types.fields]` map, after field
access (`tap_field_access`) has removed any the viewer may not see. Any other
column of the table or view, and any key of a `fields` document the map does
not name, stays inside the kernel: on the gather page, through
`/api/v1/query/{id}/execute`, to MCP, to a plugin's `query` host call and in
an export. So a backing table may carry the plugin's private state beside
what it exposes, and a column added to it later is not published until it is
added to the map.

A gather over a record type follows the same rule as a gather over items:

- With an empty `fields` list it returns every declared field the viewer may
  see, as an item gather with no `fields` returns every column of the item and
  every field the viewer may see.
- Its `fields` list names declared fields, by their logical name (`mac`), by a
  structural role (`id`, `title`, `created`, `changed`, `author`, `published`)
  or by the declared target itself (`mac_address`). A field with a
  `table_alias` that names none of the gather's relationships reads the record's
  own table and is held to the same rule. A name the record type does not
  declare is refused when the gather is saved and when it is imported, with an
  error naming the field and the record type. A stored gather that already
  names one, written before this rule, still runs: the field is dropped from it
  and the kernel logs one warning naming the field and the record type. If
  every field it lists is dropped, its rows carry the record's id alone rather
  than widening to every declared field.
  `trovato config export` writes such a gather without the field, and says so.

### Gathers that require a permission

A gather is public unless it says otherwise: its page, its route aliases, its
feed and the JSON API serve its rows to whoever asks, filtered only by item
access. A gather over your own tables, or one listing things only some roles
should see, declares the permission a viewer needs in its definition:

```json
"access": { "permission": "view network devices" }
```

Seeded from a migration, next to the definition it guards. This is the
plugin's own install code, written once by the plugin author and run by the
kernel's migration runner when the plugin installs (above); it is not an
instruction for a site builder to run by hand. The kernel has no YAML seeding
path for a plugin install today, so a migration is the only way a plugin ships
a stored gather. The table `gather_query` holds what the kernel and the plugins
ship, and nothing else: a row your migration writes serves on every site that runs
your plugin. A site that changes your gather gets a copy of its own in another table,
which your migrations neither see nor change, so write by `query_id` as shown and
do not look for a site's version. A later migration changes the shipped gather
only; a site that changed it keeps its own and can put yours back. A site's own
gather keeps an address (a route or a feed path) it already had when yours asks for the same one.
A site builder who wants to define one themselves, with no
plugin involved, instead uses the admin gather builder or a
`gather_query.<id>.yml` file with `trovato config import`, which validates the
definition the same way the builder does.

```sql
INSERT INTO gather_query (query_id, label, description, definition, display, plugin, created, changed)
VALUES (
    'ng_device_list',
    'Devices',
    'Every device seen on the network',
    '{
        "record_type": "ng_device_state",
        "access": { "permission": "view network devices" },
        "sorts": [{"field": "last_seen", "direction": "desc", "nulls": null}]
    }'::jsonb,
    '{"format": "table", "items_per_page": 50, "canonical_url": "/devices"}'::jsonb,
    'netgrasp',
    EXTRACT(EPOCH FROM NOW())::bigint,
    EXTRACT(EPOCH FROM NOW())::bigint
)
ON CONFLICT (query_id) DO UPDATE SET
    definition = EXCLUDED.definition,
    display    = EXCLUDED.display,
    changed    = EXCLUDED.changed;
```

For a gather that already exists, add the key in a later migration rather than
rewriting the whole definition:

```sql
UPDATE gather_query
SET definition = jsonb_set(definition, '{access}', '{"permission": "view network devices"}'::jsonb)
WHERE query_id IN ('ng_device_list', 'ng_device_online');
```

Declare the permission itself in `tap_perm` (see
[Defining Permissions](#defining-permissions)) so an administrator can grant it.

What the kernel then does for a viewer without it, before the query runs:

| Path | Anonymous visitor | Signed-in user without it |
|------|-------------------|---------------------------|
| `/gather/{query_id}`, its `canonical_url` or a URL alias to it, each `display.routes` path | redirect to `/user/login` | 403 |
| `display.routes` path with `?format=json`, `/api/v1/query/{query_id}`, `/api/v1/query/{query_id}/execute` | 403, JSON `error` | 403, JSON `error` |
| `display.feed` path | 403 | 403 |
| `/api/v1/queries` | the gather is left out | the gather is left out |
| menu links pointing at any of the addresses above | not drawn | not drawn |

Administrators pass, as they do everywhere, and an anonymous visitor passes if
the anonymous role holds the permission. Rows are still filtered by item access
for a viewer who passes: this is a gate in front of the query, not a
replacement for it. Only the top-level definition's `access` counts; an
include runs as part of its parent.

A gather over a lightweight-record type (`record_type`) that declares no
permission requires `access content`, the permission the published path of
item access already asks for, so it is never public by accident. Declare a
permission of your own for anything more specific.

A menu link has no permission of its own. It is drawn for a viewer only
when the address it points at is one they could open: not a gather they may not
run, and not a plugin route whose `tap_menu` permission they lack. A link under
one that is not drawn is not drawn either.

### Gather feeds

A gather declares a feed in its display config and gets an RSS 2.0 document at
the path it names and an Atom 1.0 document beside it:

```json
"feed": {
    "path": "/blog/feed.xml",
    "title": "Blog",
    "description": "Recent blog posts",
    "items": 20,
    "full_content": true
}
```

| Key | Default | Meaning |
|-----|---------|---------|
| `path` | required | Where the RSS document is served. Absolute; may carry one argument (below). |
| `paths` | none | More addresses for the same feed, under the same rules. |
| `title` | the gather's `label` | Channel and feed title. |
| `description` | the gather's `description` | Channel description and Atom subtitle. |
| `items` | 20 | Entries carried, at most 200. |
| `full_content` | `true` | Carry each post in full as HTML as well as its summary (RSS `content:encoded`, Atom `<content type="html">`). `false` sends the summary alone, so readers follow the link to the site for the rest. Always written when the gather is saved or exported, so the choice is never lost. |

The Atom document is at the path's `.atom` sibling: the last segment's extension
replaced, or `.atom` appended when it has none, so `/blog/feed.xml` is also
`/blog/feed.atom` and `/blog/feed` is also `/blog/feed.atom`. It is derived
rather than declared so every feed has Atom with no config change and there is
no second path to keep unique. Both are advertised on every page with
`<link rel="alternate">` (the `feeds` template variable: `path`, `atom_path`,
`title`; `atom_path` is empty on a link that carries no Atom URL).

**Two feeds, one Atom path.** Two RSS paths can derive the same Atom path:
`/blog/feed` and `/blog/feed.xml` both give `/blog/feed.atom`. The router
claims RSS paths and Atom paths separately, gathers in query id order, so the
outcome is the same on every start:

- Every declared RSS path is served, unless another declaration already holds
  that same RSS path. Then the gather whose query id sorts first serves it, and
  the other is skipped with a warning naming both gathers and the path.
- Paths of one gather that derive one Atom path share it: `path: /blog/feed`
  with `paths: [/blog/feed.xml]` serves both RSS paths and one
  `/blog/feed.atom`, all the same feed. The head advertises the Atom document
  once.
- When two gathers derive one Atom path, the one whose query id sorts first
  serves it. The other is served as RSS only, advertises no Atom URL, and the
  startup log warns naming both gathers.

Saving a gather through the admin form, or importing one with
`trovato config import`, refuses a feed path that another gather's feed already
declares, or whose derived Atom path another gather's already derives, naming
that gather and the path. A path that one value of another gather's argument
would produce counts too: `/author/alice/feed` and `/author/{user}/feed.xml`
both give `/author/alice/feed.atom` for Alice. Rename one of the two paths.

On a hosted network (`host` mode) feed paths are unique within a site, not
across the install. A site's own gather is compared with that site's own and
with the shipped gathers the site has not changed, so two sites may each declare
`/rss.xml` and each serves its own feed there. On a single site every gather is
compared with every other.

A page reached with an argument advertises only the argument feeds the router
serves since the last start: a feed path added or changed since then is
advertised once a restart serves it.

**The channel link.** RSS `<link>` and Atom `<link rel="alternate">` point at
the page the feed is a feed of — the address a visitor actually uses, not the
feed's own URL (that is `rel="self"`). It is chosen in this order:

1. For a feed reached with an argument, the `display.routes` path taking that
   one argument, filled with its value — `/blog/author/{user}/feed.xml` links
   `/blog/author/jeremy`.
2. The gather's `canonical_url`, if it has one.
3. The outbound URL alias of `/gather/{query_id}`, if the `url_alias` table has
   one — so a gather reachable only through an alias (no `canonical_url`, the
   way `trovato_blog`'s `blog_listing` ships: `/blog` is a URL alias, not a
   `canonical_url`, to avoid a redirect from `/gather/blog_listing` back to an
   alias that already rewrites to it) still links the address visitors use.
   Resolved per request, cached, and cleared the moment an alias is written —
   no restart needed, unlike the first two tiers.
4. `/gather/{query_id}` itself, when none of the above apply.

Every entry carries:

- an id that never changes, `urn:uuid:<item id>` (RSS
  `<guid isPermaLink="false">`, Atom `<id>`), so moving an item to a new URL
  alias does not make every reader show it again as new;
- the absolute link to the item, its URL alias when it has one;
- the author's account name (`dc:creator`, Atom `<author><name>`). An account
  name that is an email address is left out, never published;
- every taxonomy term on the item (`<category>`, Atom `<category term>`);
- a plain-text summary: the first of `summary`, `field_summary`, `field_teaser`
  or `field_description` the item has, otherwise its body (`field_body` or
  `body`) with the markup stripped and cut at a word boundary near 300
  characters;
- unless `full_content` is `false`, the full text: the fields after the first
  of the `feed` lens (by default the body), drawn as the item page draws them,
  the body through its text format. Every link and image address in it is
  absolute, built from the site's address as the entry link is, and markup
  that only works on the site (scripts, forms and their buttons) is left out.
  A post with no text, only an image, carries the image.

A full text feed carries fewer entries than `items` when its newest posts
weigh more than 8 MiB of stored data together: the newest that fit, and
always at least one. No entry is cut short.

An entry is drawn from its whole item, its type, fields and text format,
whatever columns the gather lists: an item gather that lists `id`, `title` and
`fields.body.value` carries the same text as one that lists none. The
gather's filters, order, size, stage and access are its own, and a field the
viewer may not see is in neither the summary nor the content. A gather over
another table, over a record type, or with grouped, aggregated or distinct
rows is fetched as it is.

Text is escaped exactly once, the rule the search snippet uses: extracted from
the stored markup, then escaped for XML.

Every absolute URL (links, the `rel="self"` links, the Atom feed id) is built
from `SITE_URL`, never from the request's `Host` header. The kernel logs one
warning at startup when `SITE_URL` is unset or names a loopback host.

**Access.** A feed is the requesting viewer's own execution of the gather, the
same as its page: an anonymous aggregator gets what an anonymous visitor would
see, and a gather that requires a permission answers 403 (see the table above).
Nothing is cached on the server between viewers.

**Polling.** Each response carries an `ETag`, and a feed of content a `Last-Modified`. The `ETag`
hashes the entries' ids, `changed` timestamps, links and author names, the
terms each entry carries, the names of the fields the reader is shown of each, the resolved channel link, and the feed's config, so
it moves on any of those. `Last-Modified` is the latest of: the newest entry's
`changed` (or `created`); the gather's own `changed`, so editing the feed's
title, description or other config moves it too, not only the `ETag`; and,
when the channel link resolves through a `url_alias` row rather than a fixed
path (tier 3 above), that row's own `changed`, so repointing the link moves it
as well. A request whose `If-None-Match` (or, without one, `If-Modified-Since`)
still matches gets `304 Not Modified` before terms are loaded or anything is
rendered. A feed of profiles, comments or any other kind than content sends no
`Last-Modified`, as nothing records when a field was closed to somebody: without an
`If-None-Match` it is always answered in full. A feed of content asked by
`If-Modified-Since` alone still answers `304` after a field was closed to its reader,
until an entry or the gather changes; the `ETag` tells of it at once. The query itself still runs, as the viewer, because that is what
decides what the viewer may see. An anonymous response is
`Cache-Control: public, max-age=300`; a response to a signed-in session is
`private, no-cache`, since it ran with that viewer's access.

An item's title, summary and body are not hashed directly — they can only
change through an edit to the item, the same write that bumps `changed` — but
an author's account name and a term's label are edited on a different row, so
they are hashed explicitly: the account name actually fetched for the entry
(already loaded for `dc:creator` / `<author><name>`), and each term the entry
prints, by id and label. The labels are read in one query for the whole
response, before the `304` check, never one per entry or per term. So a
renamed account or a relabelled term invalidates the `ETag` of exactly the
feeds that print it, at once, rather than waiting for the entry's next edit.

#### A feed per author, per tag, per anything the gather takes

A feed path may carry one argument, as a whole segment before the last:
`/blog/author/{user}/feed.xml`, `/tag/{term}/rss.xml`. The argument is bound
exactly the way the gather's own page binds it: by the `display.routes`
parameter mapping whose `segment` has the same name. There is no separate
argument config for feeds, and the lookup is the same code, so `tag_category`
resolves a tag slug, `user: true` resolves an account name, and anything else
is passed through.

`paths` lists more addresses for the same feed, so one declaration serves the
whole listing and each of its arguments. The stock `blog_listing` gather
(`trovato_blog`, migration `002_author_and_tag_feeds.sql`) is the worked
example:

```json
"routes": [
    {"path": "/blog/author/{user}", "params": [{"segment": "user", "param": "author", "user": true}]},
    {"path": "/blog/tag/{tag}", "params": [{"segment": "tag", "param": "tag", "tag_category": "tags"}]}
],
"feed": {
    "path": "/blog/feed.xml",
    "paths": ["/blog/author/{user}/feed.xml", "/blog/tag/{tag}/feed.xml"]
}
```

with the definition filtering `author_id` on `{"url_arg": "author"}` and
`fields.field_tags` (`has_tag`) on `{"url_arg": "tag"}`. That gives
`/blog/feed.xml`, `/blog/author/jeremy/feed.xml` and `/blog/tag/rust/feed.xml`,
each with its `.atom` sibling.

An argument that names nothing answers 404, not an empty feed: an unknown tag
slug or account name fails the lookup, and a passed-through value that matches
no row the viewer can see is treated the same way. A feed with an argument is
not in every page's head; the page reached with the same argument
(`/blog/author/jeremy`) advertises its own (`/blog/author/jeremy/feed.xml`).
A path with two arguments, an argument inside a segment (`/rss/{slug}.xml`),
or an argument no route binds is skipped at startup with a warning.

---

## The Tap System

Taps are the primary way plugins interact with the kernel. Each tap is a named hook that plugins can implement.

### Implementing a Tap

Use the `#[plugin_tap]` macro to mark a function as a tap implementation:

```rust
use trovato_sdk::prelude::*;

#[plugin_tap]
fn tap_item_info() -> Vec<ContentTypeDefinition> {
    // Return content type definitions
    vec![]
}
```

For taps that can fail, use `#[plugin_tap_result]`:

```rust
#[plugin_tap_result]
fn tap_cron(_input: serde_json::Value) -> Result<(), String> {
    // An `Err` is logged by the kernel with the plugin and tap named.
    Ok(())
}
```

### Tap and route size limit

A tap or a plugin-served route (`tap_page`) may send and receive up to
**8 MiB** each way — the input the kernel hands it and the JSON (or, for
`tap_page`, the body) it returns. Both directions share one ceiling,
`trovato_sdk::abi::PLUGIN_IO_MAX_BYTES`. Send or return more than that and the
kernel refuses the call with a documented error rather than truncating it
silently.

8 MiB is comfortably above any real page, and well inside
the 64 MiB a plugin may use in total for its own code, data and working set in
one call, so a call that uses the whole ceiling still leaves room to run.
There is nothing to opt into: every tap and `tap_page` route gets the same
limit, and a plugin built against the current SDK gets it automatically (see
`crates/plugin-sdk/src/abi.rs` for plugins built before this limit existed,
which keep working at the old 64 KB ceiling until rebuilt).

If a tap legitimately needs to send more than 8 MiB — a large export, for
instance — paginate it across multiple calls rather than asking for a larger
limit; nothing in the protocol changes to accommodate one call that large.

### Available Taps

#### Content Type Definition

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_item_info` | None | `Vec<ContentTypeDefinition>` | Register content types and fields |

#### Field Kinds

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_field_kinds` | None | `Vec<FieldKind>` | Declare the kinds of field this plugin adds, read once when plugins load |
| `tap_field_validate` | `FieldKindRequest` | `FieldValidateResponse` | Optional: normalise or refuse this plugin's values on write |
| `tap_field_render` | `FieldKindRequest` | `FieldRenderResponse` | Optional: render this plugin's values; the kernel sanitises the markup |

See [Field kinds a plugin declares](#field-kinds-a-plugin-declares).

#### Page Builder

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_component` | `LiveBlockRequest` | `LiveBlockAnswer` | Draw this plugin's live blocks on one page, all of them in one call, each time it is viewed |

See [Live blocks](#live-blocks).

#### Item Lifecycle

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_item_view` | `Item`, in the page's language | `String` of HTML, or a `RenderElement` | Add to an item's page; the kernel draws a returned render tree with the theme |
| `tap_item_view_alter` | | | Declared in the WIT, not called by the kernel yet |
| `tap_item_presave` | `{item_type, title, fields, status}` | `{"fields": {...}}` or `{}` | Before a create or update is written: the one tap that can change a write. Returned fields are merged into the item, last plugin wins per field |
| `tap_item_insert` | the created item | ignored | Notification after the row exists. It cannot refuse the write, and what it returns, an error included, is logged at most and never read |
| `tap_item_update` | the updated item | ignored | Notification after the update, as `tap_item_insert`. Also after a translation of the item was saved or removed: on the screen, by a plugin, or by a config import that changed it, which runs as the background `system` account. A tag's translation fires `tap_categories_term_update` instead |
| `tap_item_update_index` | the saved item | ignored | Notification after a create or update, for a plugin that keeps its own index |
| `tap_item_delete` | the item being deleted | ignored | Notification before the row is removed. It cannot abort the delete |
| `tap_item_access` | `ItemAccessInput` | `AccessResult` | Control item visibility |

#### Accounts

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_user_delete` | `{"user_id": "<uuid>"}` | `{"erase_column": "table.column"}` or nothing | Fires before the account row goes, so a plugin can name the column that keys its rows to the account and the kernel erases them in the same transaction |
| `tap_user_export` | `{"user_id": "<uuid>"}` | a JSON array of `UserExportData` (`plugin_name`, `data_type`, `records`) | Called by the account data export job on every enabled plugin that implements it. Return only the asking account's rows. The kernel files the answer under the plugin's own name in `export.json`; a failing plugin is listed in `plugin_errors` and does not fail the export. See [user-data-export.md](user-data-export.md) |

#### Forms

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_form_alter` | the form as JSON | the form as JSON | Change a form before it is rendered |
| `tap_form_validate` | `{form_id, values}` | `{}` or `{"errors": [...]}` | Refuse a submission, on a field or the whole form |
| `tap_form_submit` | `{form_id, values, item_id}` | ignored | Notification after a successful save, once |
| `tap_form_ajax` | `{trigger, form_id, item_id, values}` (`item_id` is the item an item form edits, which the user may edit, else `null`) | `{"commands": [...]}` or `{}` | Answer an AJAX trigger the kernel does not handle itself |

Every content and profile form goes through these taps: `item_add_{type}` and
`item_edit_{type}` (both on `/item/...` and on `/admin/content/...`), and
`user_profile_form`.

**`tap_form_alter`** receives the whole form and returns it. Plugins run in
weight order and each receives what the previous one returned, so alterations
compose. The Save button of these forms has the weight 1000: give an element a lower one to
have it above the button. The form is `{form_id, action, method, elements, libraries, ...}`;
`elements` is an object keyed by input name, and each element has a `type`
(`textfield`, `textarea`, `select`, `checkbox`, `hidden`, `markup`, `input`,
`widget`, `container`, ...), `weight`, and optional `title`, `description`,
`default_value`, `prefix`, `suffix`, `attributes`, `children`. To add a script
or stylesheet, push the name of a kernel asset library into `libraries`
(`ai_assist`, `block_editor`, `compound_field`, `file_upload`, `record_ref`);
the renderer attaches it as a file, so no inline script is needed and the page's
CSP does not change. `form_id`, `form_build_id` and the CSRF token are the
kernel's and are kept whatever a plugin returns. An input a plugin adds is
submitted and handed to `tap_form_validate`, but a content form only stores the
item's own declared fields, so store anything else from `tap_form_submit`.

```rust
#[plugin_tap]
pub fn tap_form_alter(mut form: serde_json::Value) -> serde_json::Value {
    if form["form_id"] != "item_edit_article" {
        return form;
    }
    form["elements"]["my_notice"] = serde_json::json!({
        "type": "markup", "value": "<p>Reviewed weekly.</p>", "weight": 990,
    });
    form
}
```

Declare the form taps with `serde_json::Value` (or a typed struct) in and out,
never `String`: `#[plugin_tap]` deserializes the input as the parameter's type
and serializes the return value, so a `String` parameter expects a JSON string
and refuses the object the kernel sends.

**`tap_form_validate`** receives `{form_id, values}`: the posted value of every
input the form rendered (after alteration), a multi value field as an array.
Form machinery, inputs the form did not render, and passwords are not passed.
Return `{}` to accept, or `{"errors": [...]}` where each error is either a
string (shown at the top of the form) or `{"field": "field_x", "message":
"..."}` (shown beside that input). Any error refuses the save; nothing is
written and the editor sees the form again with what they typed.

`tap_form_alter` and `tap_form_validate` of `user_profile_form` get the values of the
person's own profile, private ones included, as they get the account's.

**`tap_form_ajax`** answers an element whose `ajax` callback names a trigger
the kernel does not handle (the kernel's own is `add_{field}`, "Add another").
`POST /system/ajax` checks the CSRF header, that the form was built for this
user and that they may still open it (edit access to the item, or the type's
create permission), then dispatches with the full host API, so a handler can
read its tables. `values` are the form's current values. Return AJAX commands
(`replace`, `append`, `remove`, `add_class`, ... each with a `selector`) or
`{}`; every handler's commands are applied in order.

**`tap_form_submit`** receives `{form_id, values, item_id}` after the save
succeeded, once per save. `item_id` is the item created or updated, or `null`
for the profile form. Its return value is ignored. It cannot refuse the save;
use `tap_form_validate` for that.

#### System

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_menu` | None | `Vec<MenuDefinition>` | Register routes |
| `tap_perm` | None | `Vec<PermissionDefinition>` | Define permissions |
| `tap_admin_nav` | None | `Vec<AdminNavDefinition>` | Admin sidebar links and dashboard cards ([below](#admin-sidebar-links-and-dashboard-cards)) |
| `tap_cron` | `CronInput` (`timestamp`) | `Result<(), String>` | Background tasks |
| `tap_timer` | `TimerInput` | `{}`, or `{"error": "..."}` (fail) | One of the plugin's timers is due ([timer docs](plugin-timers.md)): **should be idempotent** |
| `tap_queue_info` | None | `[{name, concurrency, shared_with?}]` | Declare owned queues, worker concurrency and the plugins that may `queue_push_to` a queue ([queue docs](plugin-queue.md#sharing-a-queue-with-other-plugins)) |
| `tap_queue_worker` | Job payload, or `{sender, queue, payload}` for a job another plugin pushed | Any plain return succeeds. Result workers may return a retryable or permanent error | Process one queued job — **must be idempotent** ([queue docs](plugin-queue.md)) |
| `tap_cache_purge` | `{tags: [string], all: bool}` | `Result<_, String>` | Edge cache purge (B303): the tags that changed, or `all: true` for everything. A notification: only enqueue delivery (`queue_push`/`queue_enqueue`) and let `tap_queue_worker` do the actual purge, so the plugin queue's retry and backoff cover a CDN that is briefly unreachable. See [docs/deployment/cdn.md](deployment/cdn.md). |
| `tap_install` | None | `Result<(), String>` | First-time setup: once, on the first enable, after the plugin's migrations and before `tap_enable` |

#### Plugin Lifecycle

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_enable` | None | `Result<(), String>` | After the plugin's status becomes enabled (after `tap_install` on a first enable), once on each site it then runs on. An `Err(reason)` leaves the plugin disabled and the reason is shown |
| `tap_disable` | None | `Result<(), String>` | Before the status becomes disabled, on the same sites. An `Err` is logged and shown; the plugin is disabled anyway |
| `tap_uninstall` | None | `Result<(), String>` | Once, for a plugin disabled everywhere, before the kernel drops the tables its applied migrations created and forgets those migrations. An `Err` is logged and shown; the uninstall completes. The plugin stays installed and disabled, and its next enable sets it up afresh (migrations, `tap_install`, `tap_enable`) |

These are called by the plugin admin (`/admin/plugins`, whose Uninstall
button shows on a disabled plugin that has been set up),
`trovato plugin install|enable|disable|uninstall|policy`, `trovato site
plugin enable|disable`, the network admin's site and policy screens, a site's
own plugin screen, a config import that switches a plugin, and a server's
first enable of a plugin enabled by default. One action on a plugin runs at
a time, across servers. Two cases change the status without calling the
plugin, and say so: an installed plugin whose files the process cannot see,
and a `trovato plugin disable` run where the plugins cannot be loaded (so a
plugin that breaks loading can still be turned off).

Uninstall drops only the tables the plugin's applied migrations created that
no kernel migration and no other plugin's migrations create, without
`CASCADE`; it is refused before anything runs when those tables cannot be
known (the plugin's files are gone, or a migration file is missing from its
manifest or cannot be read). It also takes the plugin's permissions from every
role, on hosted sites too, and frees their names
([Defining Permissions](#defining-permissions)); a permission of a content type
that is still there stays with its roles, and one of a shipped plugin's with the
`system` roles. Enabling the plugin again gives a role back only what the plugin's
own migrations grant. Use these taps to set up what the plugin needs
when it is turned on, to stop timers and release what it holds when it is
turned off, and to remove its settings when it is uninstalled (its tables the
kernel drops itself). None is given a user.

```rust
use trovato_sdk::prelude::*;
use trovato_sdk::plugin_tap_result;

#[plugin_tap_result]
pub fn tap_enable() -> Result<(), String> {
    trovato_sdk::host::variables_set("enabled_at", "now")
        .map_err(|code| format!("could not record the enable ({code})"))
}

#[plugin_tap_result]
pub fn tap_disable() -> Result<(), String> {
    trovato_sdk::host::timer_cancel("poll").map(|_| ()).map_err(|code| format!("{code}"))
}
```

Return an `Err` through `#[plugin_tap_result]`: its reason is what the
operator sees. A running server keeps the plugins it loaded when it started,
so the enable or disable reaches every server when it restarts; the taps run
at the moment of the change, on the plugin compiled for the call.

In `host` mode a network wide enable or disable calls the tap on the network
host when the plugin runs there and on each site it runs on, each in that
site's scope (its variables, its tables' rows); an enable or disable on one
site calls it on that site alone.

#### Categories

| Tap | Input | Output | Description |
|-----|-------|--------|-------------|
| `tap_categories_term_insert` | `TermEventData` | `Result<(), String>` | After a category tag was created and the write committed |
| `tap_categories_term_update` | `TermEventData` | `Result<(), String>` | After a tag's fields or parents changed and the write committed, once per change |
| `tap_categories_term_delete` | the tag's id, a JSON string | `Result<(), String>` | After a tag was deleted and the write committed |

`TermEventData` is the tag as stored once the write committed, read with its
parents in one statement: `id`, `category`, `label`, `description`, `slug`,
`parent_ids`, `weight` and `tenant` (the site whose tag it is). The taps are
notifications: an `Err` is logged and the write stands, and a write that
rolled back calls nothing. Every writer of tags calls them: the categories
admin, `/api/v1/tag`, config import, the workflow stages (tags of the
`stages` category) and `trovato generate`. Deleting a category announces a
delete of each tag it held, and deleting a parent tag an update of each child
it leaves. A plugin keeping a derived index of tags keeps it current from
these.

```rust
use trovato_sdk::plugin_tap_result;
use trovato_sdk::types::TermEventData;

#[plugin_tap_result]
pub fn tap_categories_term_update(term: TermEventData) -> Result<(), String> {
    reindex(&term.id, &term.label, &term.parent_ids)
}

#[plugin_tap_result]
pub fn tap_categories_term_delete(term_id: String) -> Result<(), String> {
    forget(&term_id)
}
```

---

## Content Types and Fields

### Defining a Content Type

```rust
#[plugin_tap]
fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![
        ContentTypeDefinition {
            machine_name: "article".to_string(),
            label: "Article".to_string(),
            description: "News articles and blog posts".to_string(),
            title_label: None, // or Some("Headline".to_string())
            fields: vec![
                FieldDefinition::new("body", FieldType::TextLong)
                    .label("Body")
                    .required(),
                FieldDefinition::new("summary", FieldType::Text { max_length: Some(500) })
                    .label("Summary"),
                FieldDefinition::new("tags", FieldType::RecordReference("category_term".into()))
                    .label("Tags")
                    .cardinality(-1),  // Unlimited
                FieldDefinition::new("featured", FieldType::Boolean)
                    .label("Featured"),
            ],
        }
    ]
}
```

A type a plugin declares is every site's, and every site may change it for
itself: the first change gives the site its own copy, and the other sites keep
the type as declared. At each start the declaration is merged, setting by
setting, into the type and into each copy, so a field a new version adds
reaches every site, and a setting a site changed stays that site's. So a plugin
must not take the fields or settings it declared for given: read the item, and
leave out what a site took away.

- A migration that seeds a type, and leaves one that is there, works as before.
- **Never change a type with `UPDATE item_type` in a later migration.** It changes
  the shipped type alone: a site that changed the type reads its own copy, which
  the statement does not touch, so that site never gets the field or the setting,
  and `site_item_type` is closed to plugins. Declare the change in
  `tap_item_info`: the next start merges it into the shipped type and into every
  copy, beside what each site changed.
- **Every site has its own categories.** `category` is keyed by site and machine name
  (`tenant_id`, `id`). The table is closed to plugins, to raw SQL and structured
  calls alike: a plugin reads and makes categories through the host functions, which
  answer for the request's site. Only a migration may name the table, and it is run
  as it is written. To seed a category there, write `ON CONFLICT DO NOTHING`, which
  works on this release and on the ones before it; `ON CONFLICT (tenant_id, id)`
  works from this release on, and `ON CONFLICT (id)` up to the one before. A row that
  names no site is the main site's. A join of tags to their category names both,
  `c.id = i.category_id AND c.tenant_id = i.tenant_id`.
- A name that a `WITH` query of a plugin's raw SQL defines is that query, also when a
  kernel table has it: `WITH category AS (...) SELECT ... FROM category` runs as it is
  written.
- Raw SQL that reads `item_type` gets the types of the site the request is for,
  each name once, with the columns `type`, `label`, `description`, `has_title`,
  `title_label`, `plugin`, `settings` and `kind`. `site_item_type` is closed to
  plugins.
- A kernel function joins an item to its type by the item's site:
  `JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE`.

### Field Types

| Type | Rust Definition | Description |
|------|-----------------|-------------|
| Text | `FieldType::Text { max_length: Option<usize> }` | Single-line text |
| TextLong | `FieldType::TextLong` | Multi-line text with format. `settings.editor` is `"rich_text"` (the rich text editor) or `"plain"` (a text box, and what a missing setting means); a declaration sets it for a field the site does not have yet, and an administrator's choice on the field's page is kept after that. Added in B529a |
| Integer | `FieldType::Integer` | Whole numbers |
| Float | `FieldType::Float` | Decimal numbers |
| Boolean | `FieldType::Boolean` | True/false |
| Date | `FieldType::Date` | Date value |
| Email | `FieldType::Email` | Email address |
| Media | `FieldType::Media` | Media items (images, documents, video, audio): a media item id string, or an array of them when the cardinality is not 1, stored and filtered exactly as a `RecordReference`. `settings.media_types` lists the media types it takes (none for every type) and `settings.image_style` names the image style its images are drawn through. Every write refuses an id that is no media item of an allowed type, of the item's site, that the writer may view. See [The Media field](media.md#the-media-field). Added in 0.108. `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |
| File | `FieldType::File` | File upload. **Deprecated** for new fields since 0.108: use `Media`. Its values are written, served and drawn as before for all of 1.x, and the kind is removed in 2.0. A plugin that still declares one compiles with a warning; `#[allow(deprecated)]` on the declaration silences it |
| Reference | `FieldType::RecordReference(target_type)` | Reference to another item, of one content type |
| Category reference | `FieldType::CategoryReference(category_id)` | Tags of one category: a JSON array of tag uuid strings, whatever the cardinality. Every write refuses a value that is not a tag of that category. Added in B72 (0.105.0). `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |
| Link | `FieldType::Link` | A hyperlink: `{"uri": "<url>", "title": "<text>", "new_tab": true}`, `title` omitted when empty and `new_tab` omitted when false. `uri` is an absolute `http`/`https` URL or a local path (`/item/<uuid>` included); anything else (`javascript:`, `data:`, `mailto:`, a protocol-relative `//host`) is refused. Since 0.108 a value may name an item in place of an address: `{"target_item": "<uuid>"}`, with the same `title` and `new_tab`. See [Links that name an item](#links-that-name-an-item). Added in B302. `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |
| List | `FieldType::List` | One choice from a fixed set, stored as the chosen key (a JSON string). The allowed keys and labels live in `FieldDefinition::settings.allowed_values` (`FieldDefinition::allowed_values`); a written value must be one of the keys. Single or multiple is the field's ordinary `cardinality`. An exposed gather filter on a `List` field renders a select of **Any** plus its allowed values (labels shown, keys submitted) with no widget of its own, and a multiple `List` field filters with `jsonb_array_contains` rather than `equals`. Added in B302. `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |
| Telephone | `FieldType::Telephone` | A telephone number: `{"value": "<as entered>", "e164": "+<digits>"}`, `e164` filled in on write when the number has a recognisable country prefix (a leading `+` or `00`), omitted otherwise. Added in B302. `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |
| Date and time | `FieldType::DateTime` | A wall clock time in an IANA zone: `{"value": "2026-12-01T22:00", "zone": "America/New_York", "utc": "2026-12-02T03:00:00Z"}`. A writer sends `value` and `zone`; the kernel computes `utc` on every write and ignores one it is sent. A missing or unknown zone, an unparseable time and a time inside a spring forward gap are refused, naming the field; a time inside a fall back overlap is the earlier instant. Single valued. The field's `settings.default_zone` names the zone its form selects first. Gather sorts and compares by `utc`. Not indexed by search. `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |
| Plugin kind | `FieldType::Plugin { kind }` | A kind of field a plugin declares with `tap_field_kinds`: one JSON object of named parts. See [Field kinds a plugin declares](#field-kinds-a-plugin-declares). Added in the next release. `FieldType` is `#[non_exhaustive]`, so a plugin that matches on it needs a `_` arm |

### Links that name an item

A `Link` value holds an address (`uri`) or an item (`target_item`), never both:

```json
{"target_item": "0193a5a0-0000-7000-8000-000000000001", "title": "Read more"}
```

The address is not stored. Each time the value is shown, the kernel prints the
item's address as it is then, in the language of the page, so the link follows
the item when its address changes. With no `title` the text is the item's title.
A viewer who may not see the item gets nothing: no link, no title.

What a plugin sees of it:

- `item.fields` in a tap payload and in `get-item` holds the value as it is
  stored, with `target_item`. A plugin that reads `uri` finds none in such a
  value, and treats it as it treats an empty one.
- The title in that value is for the people who may see the item. Ask `get-item`
  for the item before printing either.
- A template that draws an item, and a listing that draws its rows with a
  display, get the value with its `uri` filled in, and no value when the viewer
  may not see the item. The raw rows of a gather (its JSON, and a query a plugin
  runs) have no value then either, and hold any other as it is stored, with
  `target_item`.
- The JSON API answers with the `uri` filled in, and leaves the field out when
  the caller may not see the item. The tools leave it out too, and give the
  others as they are stored, so that a caller can write back what it read.
- `save-item` accepts it wherever it accepts a `uri`. A value with both keys, or
  naming an item that is not on the site, is refused with an error for the field.
- The item is in the item reference index, as the target of a `Reference` field
  is. A link to a media item does not count as showing it: the media item stays
  as visible as it was.
- Search does not index the title of such a link, because one index serves
  every visitor. The title of a link with a `uri` is indexed as before.
- A list holding one such link is stored as the link.

This is an addition: every value with a `uri` works as before.

### Field kinds a plugin declares

A plugin can add a new kind of field (an address, a geographic point, a rating
scale) without a kernel release. It declares the kind as data: a short ordered
list of named parts, each one of the kernel's existing inputs. The kernel then
builds the form, parses and stores the value, checks it on every write path and
shows it, with no WASM call at form time or at display time. A plugin that
declares kinds and does nothing else already works.

Export `tap_field_kinds` and list it in `[taps] implements`:

```rust
use trovato_sdk::plugin_tap;
use trovato_sdk::types::{FieldKind, FieldKindPart, PartInput};

#[plugin_tap]
pub fn tap_field_kinds() -> Vec<FieldKind> {
    vec![
        FieldKind::new("myplugin:point", "Geographic point")
            .part(FieldKindPart::new("lat", "Latitude", PartInput::number()).required())
            .part(FieldKindPart::new("lon", "Longitude", PartInput::number()).required())
            .part(FieldKindPart::new("label", "Place name", PartInput::text())),
    ]
}
```

A content type names the kind with `FieldType::Plugin { kind: "myplugin:point".into() }`,
from `tap_item_info`, the add field form (it lists each enabled plugin's kinds
after the built in ones, labelled with the kind's label and plugin) or a config
file. Field settings are carried as they are; there is no settings form.

**The declaration.** A kind is named `<plugin machine name>:<name>`: the prefix
must be the declaring plugin's own name, so one plugin cannot claim another's
kind, and `<name>` is `[a-z][a-z0-9_]{0,31}`. It has a label and 1 to 16
parts. A part has a `name` (`[a-z][a-z0-9_]{0,31}`, unique in the kind), a
`label`, `required` (default false) and one `input`:

| Input | Stored as | Options |
|---|---|---|
| `text`, `textarea` | a JSON string | `max_length`, default 4096 (at most 16384) |
| `number` | a JSON number | optional `min`, `max`, `step` |
| `date` | a `YYYY-MM-DD` string | |
| `checkbox` | a JSON boolean | |
| `email`, `tel` | a JSON string | |
| `select` | the chosen key, a string | 1 to 256 `{key, label}` options |

The kernel reads the declarations once, when plugins load, and keeps them in one
registry. A declaration that fails the check (a kind not prefixed by the
plugin's name, a bad or repeated part name, more than 16 parts, a select with
no options) is refused as a whole, logged at error with the reason, and the
plugin still loads without it. Enabling or disabling a plugin takes effect when
the server restarts, as every plugin change does, and that is when the registry
is rebuilt.

**The stored shape.** A value is one JSON object mapping part names to values:
strings for every input but `number` (a JSON number) and `checkbox` (a boolean).
An empty optional part is omitted. A multi value field stores an array of such
objects. `{"lat": 45.464211, "lon": 9.191383, "label": "Milan"}` is a value of
the example above.

**The structural check.** One function, called by every write path (the item
form, the JSON item API, a plugin's `save-item`, config import and
`trovato import`), accepts a value only when it is an object holding declared
parts only, every required part is present and not empty, each part has the JSON
type its input stores, numbers are within `min` and `max`, a select value is one
of the options, text is within `max_length` and the serialised value is at most
16 KiB. A refusal shows beside the part's input on the form
(`<field>_<part>`, `<field>[<delta>]_<part>` in a multi value field) and in the
API's 422 body (`loc.lat`, `stops[1].lat`).

**Display.** With no plugin call, each non empty part is shown as escaped text
after its label.

**Two optional taps** add behaviour. Each is called at most once per plugin per
item, never per value, inside the dispatcher's ordinary time budget, with
every value of that plugin's kinds in the item and nothing else (no other
field, no user):

```json
{"values": [{"field": "loc", "delta": 0, "kind": "myplugin:point",
             "settings": {}, "value": {"lat": 45.46, "lon": 9.19}}]}
```

- `tap_field_validate` runs on every write, for the plugin's values the write
  changes, after the structural check. Answer `{"values": [<value>, ...]}` with
  the (normalised) values in the same order, or
  `{"errors": [{"field": "loc", "delta": 0, "part": "lat", "message": "..."}]}`.
  The kernel runs the structural check again on what came back, so a plugin
  cannot store a value its declaration does not allow. A trap, a timeout,
  malformed JSON or a count mismatch refuses the write with a generic message
  and logs the plugin's error: a write fails closed.
- `tap_field_render` runs once per item render. Answer
  `{"html": [<fragment per value>, ...]}`. Every fragment is sanitised by the
  kernel's HTML cleaner (a `<script>`, an event handler and a `javascript:` link
  never survive, and neither does a `class` attribute) and is at most 64 KiB.
  A failure, a timeout or a count mismatch falls back to the default display for
  that plugin's values, logged once per render at warn.

**When the plugin is disabled.** A stored value is never lost and the item page
still renders: the stored parts are shown as escaped text under their part
names. A save that leaves the field untouched succeeds. A write that changes
the field, through the form, the API, `save-item`, `trovato import` or a config
import, is refused with a message naming the kind and its plugin, and a config
import of a type that uses the kind is refused the same way. (The command line
`trovato config import` loads the enabled plugins that declare kinds so it can
check them. A config set that disables the plugin refuses the kind; one that
enables it for the first time does not carry the kind, so enable the plugin
first and import the set after.)

**Search and Gather.** The kernel indexes nothing for a plugin kind. A plugin
that wants its values searched contributes text through `tap_item_update_index`.
A Gather condition on `fields.<name>.<part>` works for a single value field
(the path reads into the stored object, as for any JSON object field); it is not
supported for a multi value field, whose value is an array.

The worked example is `plugins/trovato_field_kind_ref`: the kind
`trovato_field_kind_ref:point`, a validate tap that refuses a latitude outside
-90 to 90 and a longitude outside -180 to 180 with a message per part and
normalises both to six decimals, and a render tap. It is a test and
documentation aid, not enabled by default.

### Field Options

Every field definition, in Rust or in an `item_type.*.yml` config file, takes
these options besides its name, type and label:

| Option | Default | Meaning |
|--------|---------|---------|
| `required` | `false` | The form refuses a save without a value |
| `cardinality` | `1` | How many values: `1` single, `-1` unlimited, `n` at most `n`. The form shows each stored value plus one empty slot and an "Add another" button. Every write path refuses more than `n` (the item form, the item API, `save-item`, config import): a JSON array counts its elements, any other value counts as one |
| `settings` | `{}` | Type specific settings, and `visible_when` (below) |
| `personal_data` | `false` | Included in data exports and anonymised on account deletion |

`settings.visible_when: {field, equals}` shows the field only while `field`
(in the same type) has the value `equals`. It lives in `settings` so that a
definition without it, and a plugin built against an earlier SDK, are
unaffected. It compares the controlling field's value as the form posts it:
the option key of a select, the text of a text field, `"1"` for a checked
Boolean and `""` for an unchecked one. While it is false the form hides the
field, a save keeps the field's stored value whatever was posted for it, and
`required` is not checked. The form shows and hides it as the editor types
(`static/js/form-states.js`); without JavaScript every field starts as the
stored values say and the server applies the rule on save.

```rust
FieldDefinition::new("field_stream_url", FieldType::Text { max_length: None })
    .label("Stream URL")
    .required()
    .visible_when("field_online", "1")
```

```yaml
    - field_name: field_stream_url
      field_type:
        Text:
          max_length: null
      label: Stream URL
      required: true
      settings:
        visible_when:
          field: field_online
          equals: "1"
```

#### Rules across fields

A rule that names several fields of a type is anchored on one of them with
`FieldDefinition::rule(Rule)`, stored in that field's `settings.rules`; the
kernel lifts it into the type's rules (`item_type.settings.rules`, where a
site's own rules live) and judges it on every write path, with the same
field, code and message as a field constraint. `"title"` names the item
title in any rule. `"status"` names the item's status in a condition, compared
as the form posts it: `"1"` published, `"0"` not. A Boolean field's condition
compares `"1"` when checked and `""` when not: every value the field takes as
unchecked (`false`, `0`, `"off"`, an absent value) reads as `""`.

| Rule | Code | Meaning |
|------|------|---------|
| `Rule::AtLeastOne(vec!["title".into(), "body".into()])` | `at_least_one` | at least one named field is not empty |
| `Rule::Compare(CompareRule { left, op: CompareOp::Lt, right })` | `compare` | `lt`, `le`, `gt`, `ge`, `eq`, `ne` between two numbers, two dates (compared by date) or two text fields; skipped while either is empty |
| `Rule::RequiredWhen(RequiredWhenRule { field, when: RuleCondition::equals("topic", "other") })` | `required_when` | `field` is required while the condition holds; `RuleCondition::not_empty("company")` holds for any value |
| `.required_when_all("alt", &[RuleCondition::equals("decorative", ""), RuleCondition::equals("status", "1")])` | `required_when` | `field` is required while every condition of the list holds (added in 0.107.0) |

A type whose rule names a field it does not have, compares fields of
different kinds, or requires a field that has a `visible_when` is refused when
it is registered, with the plugin named in the log. On an update a rule is
judged only when the save changes a field it names. A type whose
`at_least_one` rule names the title lets the form leave the title empty. A
field a rule names cannot be deleted from the type until the rule is changed.

```rust
use trovato_sdk::types::{CompareOp, CompareRule, Rule};

FieldDefinition::new("cfp_closes", FieldType::Date)
    .label("CFP closes")
    .rule(Rule::Compare(CompareRule {
        left: "cfp_closes".into(),
        op: CompareOp::Lt,
        right: "event_ends".into(),
    }))
```

```yaml
    - field_name: cfp_closes
      field_type: Date
      label: CFP closes
      settings:
        rules:
          - compare: { left: cfp_closes, op: lt, right: event_ends }
```

#### What a plugin update can change afterwards

A site builder may edit any type or field a plugin declares: its label,
`required`, constraints, visibility, `filterable` and the rest, on the admin
forms. The kernel keeps those edits. At every boot it merges the plugin's
declaration into the stored type setting by setting, against the declaration
the plugin made last (kept in each field's `settings.declared`, and the type's):

- a setting nobody changed since the last declaration takes your new value, so
  a new version of the plugin reaches it;
- a setting an administrator changed keeps the administrator's value: a new
  version of the plugin cannot change it back, and its new declaration of
  that setting is ignored;
- your change to one setting and an administrator's change to another setting
  of the same field both arrive;
- a field you add is added; a field you stop declaring stays on the type, with
  its values, and the plugins page lists it for the administrator to delete;
- the type's label, description and title label follow the same rule.

A setting is a top-level key of the field definition, one key of its
`settings`, or one constraint of `settings.constraints`. The first boot of a
site on 0.108 has no record of your last declaration, so a stored setting that
differs from your declaration is taken as an administrator's and kept, and
the log says so once for each. A declaration whose merge with an
administrator's settings gives a field the kernel cannot hold (your new
`max_length` below their `min_length`) leaves that field as it is, with a
warning, and is tried again at the next boot. A config import replaces a
type with the file's definition and keeps the record, so the file's values are
kept like an administrator's.

### Working with Items

```rust
#[plugin_tap]
fn tap_item_view(item: Item) -> RenderElement {
    // Get typed field values
    let body: Option<TextValue> = item.get_text_value("body");
    let tags: Option<Vec<RecordRef>> = item.get_field("tags");
    let featured: Option<bool> = item.get_field("featured");

    // Build render output
    let (value, format) = body
        .map(|b| (b.value, b.format))
        .unwrap_or_else(|| (String::new(), "plain_text".into()));
    render::container()
        .class("article")
        .child("title", render::markup("h1", &item.title).build())
        .child("body", render::filtered_markup(&value, &format).build())
        .build()
}
```

The tap receives the bare `Item` and adds its output to the item's page. A
returned render tree is drawn with the theme's element templates; the shipped
plugins (`trovato_seo`, `trovato_book`) return a `String` of HTML instead.

### Item Structure

```rust
/// SYNC: field names and types must match `crates/kernel/src/models/item.rs`.
pub struct Item {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub item_type: String,
    pub title: String,
    #[serde(default)]
    pub fields: HashMap<String, Value>,
    pub status: i32,              // 0 = unpublished, 1 = published
    pub author_id: Uuid,
    pub current_revision_id: Option<Uuid>,
    pub stage_id: Uuid,           // defaults to live stage UUID
    pub created: i64,             // Unix timestamp
    pub changed: i64,
}
```

---

## Rendering Output

Plugins return `RenderElement` trees that the kernel converts to HTML.

### Element Types

| Type | Description | Key Properties |
|------|-------------|----------------|
| `container` | Wrapper element | Children |
| `markup` | HTML content | `#value`, `#tag`, `#format` |

The SDK builds only these two types: `render::link` is a `markup` element with
tag `a` and an `href` attribute. The renderer has no `table` or `list` type;
any other `#type` is drawn as a generic wrapper around its children.

### Using the Builder API

```rust
use trovato_sdk::render;

// Container with children
let element = render::container()
    .class("my-component")
    .attr("data-id", "123")
    .child("header", render::markup("h2", "Title").weight(-10).build())
    .child("content", render::markup("div", "Body text").build())
    .build();

// Filtered HTML (sanitized)
let body = render::filtered_markup(&html_content, "filtered_html")
    .class("content")
    .build();

// Links
let link = render::link("/path/to/page", "Click here")
    .class("button")
    .build();
```

### Weight-Based Ordering

Children are rendered in weight order (lower first):

```rust
render::container()
    .child("footer", render::markup("footer", "...").weight(100).build())
    .child("header", render::markup("header", "...").weight(-100).build())
    .child("main", render::markup("main", "...").weight(0).build())
    .build()
// Renders: header, main, footer
```

### RenderElement JSON Structure

Internally, RenderElements are JSON with `#`-prefixed metadata:

```json
{
    "#type": "container",
    "#attributes": {"class": "article"},
    "title": {
        "#type": "markup",
        "#tag": "h1",
        "#value": "My Title",
        "#weight": -10
    },
    "body": {
        "#type": "markup",
        "#tag": "div",
        "#value": "<p>Content here</p>",
        "#format": "filtered_html"
    }
}
```

---

## Host Functions

Plugins access kernel services through host functions.

### Logging

```rust
use trovato_sdk::host;

// level: "trace", "debug", "info", "warn" or "error"
host::log("info", "my_plugin", "Processing item");
host::log("error", "my_plugin", "Something went wrong");
```

The second argument is ignored: the line carries the name the kernel knows the
plugin by. It stays so that plugins already built keep working. A message is one
line of at most 8 KB. A longer one is cut and ends in `[cut: 12000 bytes]`, with
the length it had. A line break or another control character is written out
(`\n`, `\u{1b}`), and `plugin=` in a message as `plugin\=`, so nothing a plugin
logs reads as another plugin's line.

### Persistent Variables

Store configuration that persists across requests:

```rust
// Get with default (Result<String, i32>)
let value = host::variables_get("my_plugin_setting", "default_value")?;

// Set value
host::variables_set("my_plugin_setting", "new_value")?;
```

### Request Context

`host::request_language()` says which language the page is in: see
[Which Language Is This Page In](#which-language-is-this-page-in). It needs
`request-context` in `host_interfaces`.

The WIT's `request-context` interface also declares `get` and `set` (a value
for the rest of one request), but the SDK has no binding for them yet, so a
plugin cannot call them through `trovato_sdk::host`.

### Current User

```rust
// Get current user ID
let user_id = host::current_user_id();

// Check permission. This is the *effective* permission: a site administrator
// holds everything, so a plugin never needs an administrator case of its own.
// `administer site` is an ordinary permission (it gates the structure and
// configuration screens) and does not mean "is an administrator" — ask for the
// permission your plugin actually declared.
if host::current_user_has_permission("administer my_plugin") {
    // Logic for someone who may administer this plugin.
}
```

### Other Users

`host::load_users` answers public facts about users the plugin is not serving,
by id: name, status (`"active"` or `"blocked"`), timezone, language and when
the account was created. Never an address, a password hash or the user's
`data`; no capability grants an address. It needs `user-api` in
`host_interfaces` **and** `user_directory = true` under `[capabilities]`:
declaring `user-api` alone does not grant it, and the call is refused with
`ERR_USER_DIRECTORY_DENIED`.

```toml
[capabilities]
host_interfaces = ["user-api"]
user_directory = true
```

```rust
// Up to 100 ids a call, one database query for the whole batch. Ids that
// name no user are left out; a malformed id or more than 100 is refused.
let users = host::load_users(&["0190...", "0190..."])?;
for user in users.iter().filter(|u| u.status == "active") {
    // user.name, user.timezone, user.language, user.created
}
```

Look a digest's recipients up in batches of 100, not one at a time.

`host::find_user_by_name` and `host::find_users_by_name_prefix` answer the
same shape, by name instead of by id, so a plugin can resolve a name a person
typed to the account it names, also one its own tables have never seen. Both need the same capability as `load_users`; no new manifest key.

```rust
// Exact match, case-insensitive the same way login matches a name.
match host::find_user_by_name("jsmith") {
    Ok(Some(user)) => { /* user.id, user.name, ... */ }
    Ok(None) => { /* no such user */ }
    Err(code) => { /* refused; see plugin-error-codes.md */ }
}

// A short, sorted list for an autocomplete widget as the plugin's user
// types; at most 10 results, not caller-configurable.
let matches = host::find_users_by_name_prefix("js")?;
```

Neither call filters a blocked account or the anonymous account out of its
answer: the visibility rule is the one `load_users` already has — nothing
beyond the `user_directory` capability gate itself, the same rule the
kernel's own `/admin/people` listing uses for an administrator. A plugin that
only wants to offer active accounts checks `user.status == "active"` itself,
the same way the `load_users` example above does.

ABI: `load-users` is in the existing `user-api` interface, with a new
manifest capability, `user_directory` (B73 in 0.105.0). `find-user-by-name`
and `find-users-by-name-prefix` are two more functions in the same interface,
sharing that capability (B179 in 0.105.0). No existing signature changed.

### Mailing a Member

`host::mail_send_to_user` sends a plain text message to one of the site's
members, by user id. The kernel looks the address up: the plugin never sees
it, in a return value, an error or a log line. It needs `mail` in
`host_interfaces` **and** `mail_users = true` under `[capabilities]`;
declaring `mail` alone still means the site contact address only, and this
call is refused with `ERR_MAIL_USERS_DENIED`.

```toml
[capabilities]
host_interfaces = ["mail"]
mail_users = true
```

```rust
match host::mail_send_to_user(&user_id, "Your weekly digest", &body) {
    Ok(()) => {}
    // The member unsubscribed from this plugin's mail: do not retry.
    Err(trovato_sdk::host_errors::ERR_MAIL_OPTED_OUT) => {}
    // Unknown, blocked or no address: do not retry either.
    Err(trovato_sdk::host_errors::ERR_MAIL_RECIPIENT_UNAVAILABLE) => {}
    // A bucket is spent: try again later.
    Err(trovato_sdk::host_errors::ERR_MAIL_RATE_LIMITED) => {}
    Err(code) => return Err(format!("mail failed: {code}")),
}
```

Every message goes from the site's `from` address and ends with a footer
linking to `/user/mail/unsubscribe/{token}`; the same link is in its
`List-Unsubscribe` header, with `List-Unsubscribe-Post:
List-Unsubscribe=One-Click`, so a mail client's unsubscribe button works. The
opt out is per member and per plugin. A member sees what they turned off on
their account page and can resubscribe there; the plugin is only ever told
`ERR_MAIL_OPTED_OUT`. It is told the same of a member who unticked "Notify me by
email" there, which stops the mail of every plugin.

Two buckets apply, and a refusal from either is `ERR_MAIL_RATE_LIMITED`:
`mail_users`, 1000 messages an hour per plugin, and `mail_recipient`, 10 an
hour per plugin and member.

**Many recipients: enqueue one job per recipient.** Do not loop over members
inside `tap_cron`. Every plugin's `tap_cron` shares one dispatch that the
kernel stops after 150 seconds, and each message is an SMTP round trip, so a
long loop is cut off partway with no record of who was mailed. Instead,
`host::queue_push` one job per recipient from `tap_cron` and send in
`tap_queue_worker`. A failure retries that one recipient, not the whole
list, and the work spreads over as many cron cycles as it needs. Make the
worker idempotent, as every queue worker must be. Look recipients up with `host::load_users` in batches of
100 first if the plugin needs their names or languages.

ABI: a new function, `send-to-user`, in the existing `mail` interface and a
new manifest capability, `mail_users` (B73 in 0.105.0). No existing
signature changed.

### Signing a JWT

`host::crypto_sign_jwt_es256` signs a JWT with ES256, using a key the operator
holds. The key material never crosses into WASM memory: the plugin names it by
a short `key_ref`, never a raw environment variable or file path of its own
choosing, and the host refuses a `key_ref` nothing maps for this plugin,
parses and caches the key, signs, and returns the compact JWS. Needs
`crypto-api` in `host_interfaces`; no manifest capability gates it, because
what gates a plugin's use of a key is the operator's own mapping, below.

```toml
[capabilities]
host_interfaces = ["crypto-api"]
```

The operator maps a plugin's `key_ref` to an environment variable or a file,
each holding a PEM PKCS#8 P-256 private key (the `.p8` format Apple issues for
APNs), in the `crypto_signing_keys` site config entry — a config set's
`variable.crypto_signing_keys.yml`, imported with `config import` the way any
other site variable is:

```yaml
key: crypto_signing_keys
value:
  - plugin: apns_bridge
    key_name: apns_main
    env_var: APNS_SIGNING_KEY
```

A plugin may use only the keys mapped for it: a `key_ref` nothing maps, and a
`key_ref` mapped to a *different* plugin, both answer
`ERR_CRYPTO_KEY_UNMAPPED` — the host never says which, so a refusal cannot be
used to probe who a key belongs to.

An APNs provider token names the key in the header's `kid` and the team and
issue time in the claims:

```rust
let header = JwtHeader::with_kid("TEAM_KEY_ID");
let claims = serde_json::json!({
    "iss": "TEAM_ID",
    "iat": now_unix_seconds(),
});
match host::crypto_sign_jwt_es256("apns_main", &header, &claims) {
    Ok(jws) => { /* "bearer {jws}" in the APNs request's Authorization header */ }
    Err(trovato_sdk::host_errors::ERR_CRYPTO_KEY_UNMAPPED) => { /* ask the operator to map it */ }
    Err(code) => return Err(format!("sign-jwt-es256 failed: {code}")),
}
```

`header` carries `typ`, `kid` and `cty` only: the host always signs with
`alg: ES256` regardless, and a header built by hand (outside the SDK's typed
wrapper) that names a different `alg` is refused rather than overridden.

ABI: a new function, `sign-jwt-es256`, in the existing `crypto-api` interface;
no existing signature changed (B273 in 0.106.0).

### Item Operations

Declare `item-api` in `host_interfaces`. Every call acts as the user the plugin
is handling a request for, with that user's answer; from cron or a queue worker
the plugin needs `item_background = true`, and then acts with kernel authority.

```rust
use trovato_sdk::host;
use serde_json::json;

// Load: `None` when the item is missing or the user may not view it.
let item = host::get_item(&id)?;

// Create (needs `type`) or update (a non-nil `id`).
let created = host::save_item(&json!({ "type": "page", "title": "Hello", "language": "en" }))?;
let updated = host::save_item(&json!({ "id": id, "title": "Hello again" }))?;

// Move to a stage by machine name, by the editorial workflow's rule: an
// unknown name is `ERR_PARAM_DESERIALIZE`, a move the user may not make is
// `ERR_ITEM_ACCESS_DENIED`. Without `stage`, a create lands on the default
// stage and an update stays where it is.
let moved = host::save_item(&json!({ "id": id, "stage": "curated" }))?;

// Save a decision that took a while (a verdict from a queue job) only over what
// it was decided on: refused with `ERR_ITEM_CHANGED`, nothing written, once
// somebody has saved the item since, or while a draft is ahead of the published
// revision, so decide again a few times at most. Never read again and then save
// without it. It guards the revision: a save and a config import that changes
// the item make one, and a domain move does too. SQL of your own that writes
// `item` makes none, so nothing sees that change.
let judged = item.current_revision_id;
let verdict = host::save_item(&json!({ "id": id, "status": 1, "expected_revision_id": judged }))?;

// Give an item its web address, on a create or an update, as the item form's
// address field does: a path on the item's stage and in its language. A kernel
// path or another page's address is `ERR_ITEM_ADDRESS_TAKEN`, and what is no
// path `ERR_ITEM_INVALID_FIELDS`, both before anything is written.
let named = host::save_item(&json!({ "id": id, "address": "/my-topic" }))?;

// Delete: `Err(ERR_ITEM_NOT_FOUND)` when no item has that id.
host::delete_item(&id)?;

// Load what the user may view, in full, on the request's stage.
let pages = host::query_items(&json!({ "type": "page", "limit": 20 }))?;

// Search the site as the acting user, with the access rules of `/search`.
// `item_ids` restricts to your own grouping (at most 10,000, else
// ERR_ITEM_SEARCH_IDS_TOO_MANY); `limit` is at most 50; `excerpt` is HTML.
let hits = host::search_items(&json!({
    "query": "memcache", "types": ["blog"], "item_ids": group_item_ids,
    "sort": "newest", "offset": 0, "limit": 10
}))?;                                                            // hits.items, hits.total

// Translations: read many items' at once, write one language at a time.
let translations = host::list_translations(&[&id_a, &id_b])?;   // ≤ 100 ids
let saved = host::save_translation(&json!({
    "item_id": id, "language": "it", "title": "Ciao", "fields": {"body": {"value": "…", "format": "plain_text"}}
}))?;
let removed = host::delete_translation(&id, "it")?;              // Ok(false): there was none
```

For a listing, use a query (below): `query_items` takes one type, one order and
no joins, and returns whole items rather than the columns a list shows.

A translation write is an edit of the item. It needs `edit` access, or
`translate content` and `view`, as the admin translation screen does. The
field write gate applies, `tap_item_update` fires on the other plugins, and
the item cache drops the item. A language the site does not have, or the item's
own language, is `ERR_PARAM_DESERIALIZE`. A plugin does not need
`item_translation` in `db_tables` for any of this.

A translation is stored as an item, and every write keeps the words before it as a
version. What `save_translation` is sent for a field that is the same in every
language (a number, a file, a reference, unless the field's
`settings.translatable` is `true`) is left out, with a line in the log. A whole
link is accepted, and its title is kept. `delete_translation` takes the language
off the site and keeps its words. `get_item` with a translation's own id answers
nothing.

`item_translation` is a view of the published translations on Live, for a query
of your own that joins them: declare it in `db_tables` to read it (a query of your `raw_sql` reads it without).
A `db` write to it is refused. In its `fields`, a link whose address is the original's is only its
title, at `_words.<field>.title`, and a value that is the original's is left out.

On a type with a moderation workflow a translation goes through it, by itself, as an
item that `save_item` writes without a `moderation_state` does. A first translation
starts in the workflow's default state, so **`save_translation` does not publish it**.
Later saves stay in the state the words are in, where the acting user may save in it;
over published words they may not publish, a save makes a draft beside them. A save or a `delete_translation` that
needs a move the acting user may not make is `ERR_ITEM_ACCESS_DENIED`. The words that
come back are those that were saved; `list_translations` and `item_translation` hold
the published ones only. A person publishes a draft on the translate screen, or an
agent with the tool `item_translation_save`. On any other type a save publishes,
except when a person's draft waits: the save then goes on with that draft and
publishes nothing.

A write is the same write a person makes on the edit form. It goes through the
kernel's item service, so the other plugins' `tap_item_presave`,
`tap_item_insert` or `tap_item_update`, `tap_item_update_index` and
`tap_item_delete` fire, the field and publish gates apply, a revision is
recorded, and the item's page shows the change at once.

A tap that handles one of those writes may write items too. The nested write
fires its taps on every plugin except those whose write tap is already running
around it, so a plugin never sees its own write come back into the handler that
made it, and a write nested four write taps deep is refused with
`ERR_ITEM_WRITE_DEPTH`. Every error code is listed in
[plugin-error-codes.md](plugin-error-codes.md#item-api-errors).

### Queries

Declare `query` in `host_interfaces`. `host::query` runs a Gather definition,
the JSON a site's gather is stored as, through the same pipeline as a gather
page, for the user the plugin is acting for:

```rust
use trovato_sdk::host;
use serde_json::json;

// The newest blog and news posts, each with the URL it is served at.
let page = host::query(
    &json!({
        "base_table": "item",
        "filters": [
            {"field": "type", "operator": "in", "value": ["blog", "news"]},
            {"field": "status", "operator": "equals", "value": 1}
        ],
        "fields": [{"field_name": "id"}, {"field_name": "title"}, {"field_name": "created"}],
        "sorts": [{"field": "created", "direction": "desc"}]
    }),
    &json!({"per_page": 10}),
)?;
for row in &page.items {
    let (title, url) = (&row["title"], &row["url"]); // url: the alias, or /item/{id}
}

// One field of one item, found by the address it is served at.
let doc = host::query(
    &json!({
        "base_table": "item",
        "item_type": "docs",
        "filters": [{"field": "url", "operator": "equals", "value": "/learn/install"}],
        "fields": [{"field_name": "fields.markdown", "label": "markdown"}]
    }),
    &json!({"per_page": 1}),
)?;
```

The kernel decides what the query sees, and the plugin cannot change it: an
item query reads only what the viewer may view, on the request's stages, in its
language, with the fields they may not see removed, and `stage_aware = false`
is refused. An item row may show a value under a name like `id` or `author_id`
(a label, a `fields.` path); what the viewer may see is decided by the item's
own columns. An output key starting with `_access_` is refused (-80): the
prefix is the kernel's. A query over one of the plugin's own tables (migration-owned or in
`db_tables`) reads it as it is. An item query may join the kernel's join tables
and the plugin's own tables; a query over the plugin's own table may not join
`item`. A page holds at most 100 rows (`has_next` says whether there is more),
and a definition carries at most 32 filters, 8 sorts and 3 relationships.
From cron or a queue worker an item query needs `item_background`. Every error
code is in [plugin-error-codes.md](plugin-error-codes.md#query-errors), and
the design is [plugin-query-surface.md](design/plugin-query-surface.md).

Two columns of an item query are not in the `item` table. `comment_count` is
how many comments a visitor of the item sees. `last_activity` is when the item
was last changed or, if later, when the newest of those comments was made, so a
"recent posts" list sorts by it instead of reading comments:
`"sorts": [{"field": "last_activity", "direction": "desc"}]`. Either can be a
field, a sort or a filter; `last_activity` is returned only when `fields` names
it.

An item query lists content. `"kinds": ["comment"]` lists comments instead: their
`host_id` is the item each is on, `created` when it was made and `fields.body` its
text. The reader gets the comments the item's own page would show them: published,
on an item they may view, and under no deleted comment. Ask for them alone: beside
`content` they are left out. A filter or an `exists` on
`host_id` narrows them to one item, or to the items of one group.

`filter_groups` add `or` (and nested `and`) to a definition, at most three deep.
Every grouped filter counts toward the 32. Over the plugin's own table,
`group_by`, `aggregates` (`count`, `sum`, `min`, `max`, `avg`), `having` and
`distinct` summarise rows; they are refused on content (-80), where they would
count rows the viewer may not see:

```rust
// Votes per item, for items with at least two.
let tally = host::query(
    &json!({
        "base_table": "my_votes",
        "group_by": ["item_id"],
        "aggregates": [{"function": "count", "label": "votes"},
                       {"function": "sum", "field": "score", "label": "total"}],
        "having": [{"field": "votes", "operator": "greater_or_equal", "value": 2}],
        "sorts": [{"field": "total", "direction": "desc"}]
    }),
    &json!({}),
)?;
```

Both are described in
[Design-Query-Engine.md](design/Design-Query-Engine.md#filter-groups-and-aggregates).

### Text Formats

Declare `text-format` in `host_interfaces`. **A plugin that renders HTML a user
wrote must pass it through `host::filter_text` before returning it.** The
kernel filters the fields it renders itself; it does not filter what a plugin
returns, so user HTML a plugin echoes unfiltered is a stored XSS.

```rust
use trovato_sdk::host;

// The same filter the kernel applies when it renders a field in that format.
let safe = host::filter_text(&comment_body, "filtered_html")?;
```

The format must be one the user the plugin is acting for may use, by the rule
the item forms apply: `plain_text` always, and any other format with its
`use <format>` permission (`use filtered_html`, `use full_html`, or that of a
format the site added at `/admin/config/formats`). Anything else is an error,
never the text unfiltered: `ERR_TEXT_FORMAT_NOT_PERMITTED` (-70) for a format
the user may not use, `ERR_TEXT_FORMAT_UNKNOWN` (-71) for one that does not
exist, `ERR_TEXT_FORMAT_TOO_LARGE` (-72) when the result is larger than the
output buffer. Filter with the format the text was written in, and when the
author's format is not one the viewer's request may use, fall back to
`plain_text`, which is always allowed and escapes everything.

### Calling an AI Provider

Declare `ai-api` in `host_interfaces` and call `host::ai_request`. The AI types
(`AiRequest`, `AiRequestOptions`, `AiMessage`, `AiUsage`, `AiOperationType`,
`AiRequestContext`, `AiRequestDecision` and `AiResponse`) are
`#[non_exhaustive]`, so a later minor release can add a field or a variant
without breaking your plugin: build them with their constructors and `with_`
setters, never a struct literal, and match an enum with a wildcard arm. The
`trovato_ai` field rule is the model:

```rust
use trovato_sdk::host;
use trovato_sdk::types::{AiMessage, AiRequest, AiRequestOptions};

let request = AiRequest::chat(vec![
    AiMessage::system("Respond with only the requested content."),
    AiMessage::user(&prompt),
])
.with_options(AiRequestOptions::new().with_max_tokens(500));
let response = host::ai_request(&request)?;
```

The kernel serves `Chat` and `Embedding` (`AiRequest::embedding(text)`) and
refuses any other operation, including one named by a newer SDK, with
`ERR_AI_OPERATION_UNSUPPORTED` before it looks for a provider.

The access verdicts `AccessResult` and `FieldAccessResult` are
`#[non_exhaustive]` for the same reason: return their variants as before and
match them with a wildcard arm. Unreadable item and comment access answers count as Deny, including unknown
variants and malformed JSON. An unreadable field vote hides that field. An
unreadable batch is no answer at all and hides every field of the request, because
its coverage is unknown ("Field access" below).
These rules keep a broken or newer plugin from opening access.

### Reaching private addresses from plugins

A plugin's outbound HTTP (`request` and the streaming `http-open`) refuses a
private or loopback destination by default: no plugin reaches `127.0.0.1`,
`10.0.0.0/8`, `192.168.0.0/16`, `fd00::/8`, `169.254.0.0/16` (which includes
the cloud-metadata address), a hostname ending `.local`, `.internal` or
`.localhost`, or `localhost` itself, and a redirect to any of those is
refused mid-chain even when the first hop was public. This is the kernel's
SSRF fence; it exists because a plugin's URL is frequently built from
something a visitor supplied, directly or indirectly, and a kernel that
followed it anywhere could be turned into a proxy onto the site's own LAN.

An operator can still let one named plugin reach one named destination,
through the `PLUGIN_HTTP_PRIVATE_ALLOW` server setting (see
[INSTALL.md](../INSTALL.md)): there is no manifest declaration or runtime
call a plugin itself can make for this; it is an operator's decision, made
outside the plugin entirely. The setting is a comma-separated list of

```
<plugin_machine_name>@<destination>:<port>
```

entries, where `<destination>` is an IPv4 literal, a bracketed IPv6 literal, a
CIDR range, or a hostname, and `<port>` is required. For a purge plugin
reaching a self-hosted Varnish cache:

```
PLUGIN_HTTP_PRIVATE_ALLOW=trovato_cdn_purge@10.0.0.5:6081
```

Only a request from `trovato_cdn_purge`, to `10.0.0.5`, on port `6081`,
clears the fence this way. The match is exact and narrow on purpose: the
calling plugin's machine name, an `http`/`https` scheme, the exact port, and
the destination (literal equality, CIDR containment, or, for a hostname
entry, case-insensitive name equality). A different plugin, a different
port, or any other destination (including the same address on a different
port) still meets the refusal every request meets by default. The grant
covers the first request only: every redirect hop, even one back to the
granted destination itself, meets the same refusal a redirect to any other
private target always does. An entry is per plugin and per port
because granting a destination more broadly than the one plugin and the one
port that needs it is exactly the access an operator reaching for this
setting is trying to avoid.

Whatever an entry names, link-local (including the cloud-metadata address),
multicast, broadcast and unspecified addresses can never be reached this way.
A literal destination naming one refuses the server from starting at all, as
does a CIDR whose own network address is one; a broader or misaligned CIDR
that merely contains one (`169.0.0.0/8` contains `169.254.169.254`) starts
fine and is instead refused per request, the same way a hostname entry that
happens to resolve to one is refused at request time. A malformed entry, one
missing its port, or one naming a plugin that parses but is not installed
also gets attention at startup: the first two refuse to start, naming the bad
entry; the last logs one warning and is otherwise inert, since the plugin may
simply not be installed on this deployment yet.

### Geocoding: an address to coordinates

Declare `geo` in `host_interfaces`. `host::geocode` turns an address into a
point through the site's `geo.geocode` slot (the operator chooses the provider,
for example `plugins/trovato_geo_nominatim`; see
[deployment/geocoding.md](deployment/geocoding.md)). The kernel validates the
request (the address at most 512 characters), answers from its cache when it
can, and otherwise asks the providers in order, never faster than each one's
declared interval. **A failure to geocode is an answer, not an error**: the
result is `Found { latitude, longitude, label, accuracy }`, `NotFound`,
`Temporary`, `Permanent` or `Unavailable` (only the built in provider is
chosen; when providers were asked and all failed, `Temporary`), so a save can go on without a point.

The pattern for an address field kind is `tap_field_validate` (field kinds, above)
filling the point parts and leaving them empty on anything but `Found` (clear the old point first, so an edited address never keeps the previous address's coordinates):

```rust
#[plugin_tap]
pub fn tap_field_validate(request: FieldKindRequest) -> FieldValidateResponse {
    let values = request.values.iter().map(|entry| {
        let mut value = entry.value.clone();
        // A point saved with an earlier address is not this address's point.
        for part in ["lat", "lon", "label"] {
            value.as_object_mut().map(|o| o.remove(part));
        }
        let address = value.get("address").and_then(Value::as_str).unwrap_or("");
        if let Ok(GeocodeResponse::Found { latitude, longitude, label, .. }) =
            host::geocode(&GeocodeRequest::new(address))
        {
            value["lat"] = json!(latitude);
            value["lon"] = json!(longitude);
            value["label"] = json!(label);
        } // any other answer: the point stays empty and the save succeeds
        value
    }).collect();
    FieldValidateResponse::accept(values)
}
```

`plugins/test_geo_caller` is this plugin, tested end to end. Set `country` (two
letters) and `language` on the `GeocodeRequest` to bias the answer. **The address
is sent to the operator's geocoding vendor**: say so wherever your plugin's
users type one. A lookup may wait up to two seconds for a provider's turn, inside
the time your tap may run, so geocode a few addresses per save, not hundreds.
To be a provider yourself, implement `tap_slot_geo_geocode` (a
`GeocodeRequest` in, a `GeocodeResponse` out) and declare
`[slots] provides = ["geo.geocode"]`, with `[slots.min_interval_ms]` if your vendor
limits callers; a provider declares neither `db` nor `mail`.

### Timers

Declare `timer` in `host_interfaces` and `tap_timer` in `taps`. A timer runs
work at a known Unix second, once or every `repeat_secs`, on exactly one
server; the kernel calls `tap_timer` with its name and payload. Use it for
work due at a time you know, and `tap_cron` for routine sweeps.

```rust
use trovato_sdk::host;
use trovato_sdk::types::TimerRequest;

host::timer_set(&TimerRequest {
    name: format!("close:{poll_id}"),
    run_at: closes_at,
    repeat_secs: None,
    payload: serde_json::json!({ "poll": poll_id }),
})?;
host::timer_cancel(&format!("close:{poll_id}"))?;
```

Setting a name again replaces the timer. A plugin sees and changes only its
own timers. Errors -95 to -98 say which limit refused it. The whole contract,
retries and the exactly once guarantee are in [plugin-timers.md](plugin-timers.md).

---

## Access Control

### Items of other kinds

The item taps are about content. Comments, media items, category tags, form
submissions and profiles are stored as items too, and a plugin hears nothing
of them unless its manifest names their kind:

```toml
name = "my_plugin"
description = "Checks uploads"
version = "1.0.0"
item_tap_kinds = ["media"]

[taps]
implements = ["tap_item_insert", "tap_item_update"]
```

The key goes above the first table. It covers `tap_item_presave`,
`tap_item_insert`, `tap_item_update`, `tap_item_update_index`,
`tap_item_delete` and `tap_item_view`. The plugin hears of content as well as of
the kinds it names, and every item payload it gets says which it is, in `kind`:

```rust
#[plugin_tap]
pub fn tap_item_insert(item: serde_json::Value) -> serde_json::Value {
    if item["kind"] == "media" {
        // A new media item: a file somebody uploaded.
    }
    serde_json::json!({})
}
```

Take the item as a `serde_json::Value` to read `kind`; the SDK's `Item` leaves
it out. A plugin without the key gets the payload it always got, with no
`kind`.

- The kinds are the rows of the `item_kind` table: `content`, `comment`, `tag`,
  `form`, `profile`, `media`. A name that is not there refuses the plugin when
  it loads, and the message names the plugin and the kind.
- `tap_item_access` is never asked about an item of another kind, listed or
  not. Media and comments have access rules of their own.
- A comment fires `tap_item_insert`, `tap_item_update` and `tap_item_delete`,
  beside `tap_comment_insert`, `tap_comment_update` and `tap_comment_delete`.
- A profile is made and deleted with its account, and neither fires an item tap.
  Saving one fires `tap_user_update`, once, as a change of the account does, beside
  `tap_item_update` for a plugin that names `profile`.

A comment tap gets the whole comment: `id`, `item_id`, `parent_id`, `author_id`,
`subject`, `body`, `body_format`, `status`, `created`, `changed`, `tombstone` and
`depth`. A site may add fields to its comments. When the comment has a value in
one, the payload also has `fields`, an object of the values by field name:

```rust
#[plugin_tap]
pub fn tap_comment_insert(comment: serde_json::Value) -> serde_json::Value {
    if let Some(rating) = comment["fields"]["rating"].as_i64() {
        // A comment with a rating.
    }
    serde_json::json!({})
}
```

The names are the site's, so read one only where a setting of your plugin names
it. The values are all there, those limited to a role too: do not show them to
somebody without asking. When the comment's type adds fields, the payload also has
`public_fields`: what a visitor who is not signed in is shown of them, value by value
under the field's name, and `null` for one that has nothing to show. A link to an
item that visitor may not open is not in it, its text included. A link to one they
may open has a `title`, its own or else the item's in the item's own language, and
not the item's id. This holds for a link to an item picked as one: an address that was
typed, `/item/<id>` too, is there as typed. A field that points at an item or a tag is
left out. Send no other value to a service outside the site.

### Implementing Access Control

```rust
#[plugin_tap]
fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    // ItemAccessInput provides lightweight access fields (not the full Item):
    //   item_id, item_type, author_id, operation, user_id,
    //   user_authenticated, user_permissions, stage_id, stage_machine_name,
    //   status (1 published), fields (only the ones declared in [access])

    // Only handle our own content types
    if input.item_type != "my_plugin_type" {
        return AccessResult::Neutral;
    }

    // Example: a signed in author can always access their own items, drafts
    // included, so the explicit unpublished grant. Check
    // `user_authenticated`: the anonymous visitor's id is the nil UUID, which
    // is also the author of every config imported item.
    if input.user_authenticated && input.user_id == input.author_id {
        return AccessResult::GrantUnpublished;
    }

    // Example: a field this plugin declared decides who else sees a
    // published item. A plain Grant never opens a draft.
    if input.operation == "view"
        && input.fields.get("field_audience").and_then(|v| v.as_str()) == Some("members")
        && input.user_authenticated
    {
        return AccessResult::Grant;
    }

    // Defer to kernel's permission fallback ("{operation} {type} content")
    AccessResult::Neutral
}
```

### What the input carries

Besides the item's id, type, author, stage and the viewer, the input carries:

- `status`: the item's status, `1` published, anything else not.
  `input.is_published()` reads it. The kernel always fills it; it is an
  `Option` only so a plugin built against this SDK reads `None` from a kernel
  older than the field.
- `fields`: the item fields this plugin declared it reads, with their stored
  values, and no other field. A plugin declares them per item type in an
  `[access]` table in its `.info.toml`:

  ```toml
  [access]
  fields = { trip = ["field_audience"], event = ["field_audience", "field_venue"] }
  ```

  Each key is an item type machine name and each value the field machine
  names read for it. An item of a type not named gets an empty map, as does a
  declared field the item does not have. Each plugin gets only its own
  declared fields, never another plugin's. The values are the ones the
  viewer is shown: on the item page the item the kernel already loaded for
  the check, and in a gather or a search's plugin region the declared keys
  selected in the listing's own query, row by row, so a stage's pending
  revision is decided from its own fields and no extra query runs.

  A plugin that declares fields for a type decides that type: when the
  kernel cannot ask it about an item of the type (its input would be over
  the 8 MiB a plugin input may be, or the call traps or runs out of time),
  the item counts as denied by it rather than left to the role permissions.
  A plugin that declares nothing keeps the rule of every tap: a failed call
  is no answer.

**Note:** The kernel already handles published-item access (checking `"access content"` permission) and has a permission fallback that checks `"{operation} {type} content"`. Most plugins should return `Neutral` and rely on this built-in behavior. Only implement `tap_item_access` if you need custom logic beyond standard permission checks.

### AccessResult Values

| Value | Meaning |
|-------|---------|
| `Grant` | Allow a **published** item. On an item whose status is not published it counts as Neutral. For a user who is not signed in, `view` only. |
| `GrantUnpublished` | Allow the item whatever its status, unpublished included. For a user who is not signed in, `view` only. |
| `Deny` | Explicitly deny (wins over both grants) |
| `Neutral` | No opinion (let other plugins decide) |

**A plain Grant never opens a draft.** A rule written about a type or an
audience ("members see trips") returns `Grant`, and the kernel counts it only
on a published item, so the rule cannot open drafts by accident. A plugin that
means to open an unpublished item, such as the author's own draft, returns
`GrantUnpublished`.

**The published fast path does not ask plugins.** Viewing a published item on
a stage that is not Internal is allowed to any viewer holding `access content`
before any plugin is asked, so a `Deny` does not hide a published Live item
from such a viewer. Unpublish it instead, or take `access content` from the
role. (B411 measured asking the plugins there for a Deny: with the stock
plugins a 1,000 item listing went from p50 5.38 ms to 46.68 ms, a call per
plugin per published row, and it was left out pending a ruling.)

**Where the plugins are asked at all.** The plugins answer only once the
earlier steps of the access rule have passed, so a `Deny` (and a grant) has
no effect on the site administrator or the kernel's background work, which
are allowed everything; on an item a group type governs for the operation,
which group rules alone decide; or on the published fast path above. Past
those, a `Deny` holds: on unpublished items, on edit and delete, and for
viewers without `access content`.

**Aggregation rule:** Deny > grant > Neutral, where a plain Grant on an
unpublished item is Neutral. If all plugins return Neutral, the kernel falls back to role permissions: `"{operation} any content"`, `"{operation} any {type}"` and `"{operation} {type} content"`, then for the item's signed in author `"{operation} own content"` and `"{operation} own {type}"`, and for an author viewing their own unpublished item, `"view own unpublished content"`.

**A visitor with no session cannot be granted a write.** A `Grant` of any operation but `view` to a user whose `user_authenticated` is false is ignored: the kernel counts it as Neutral and logs a warning naming the plugin, once per plugin and operation. The anonymous user is never an item's author either: its id is the nil UUID, which is also the author of every item written by config import, so the "own" permissions never reach it. A site that does want anonymous visitors to edit grants the anonymous role a permission for any author's items, such as `edit {type} content` (declared by `crud_for_type`) or `edit any content`, which still works. A `Grant` of `view` to the anonymous visitor works as before.

### Field access (`tap_field_access`)

`tap_field_access` decides which fields of a type a viewer may see (`"view"`)
or change (`"edit"`). One dispatch decides a batch of fields:

```rust
#[plugin_tap]
pub fn tap_field_access(input: FieldAccessBatchInput) -> FieldAccessBatchResult { /* ... */ }
```

`FieldAccessBatchInput` carries `user` (`user_id`, `authenticated`,
`permissions`), `item_type`, `operation`, `fields` and an optional `item`.
`item` is present when the decision is about a real item and holds
`groups`: every group that holds the item (and the item itself when it is a
group), each with `group_id`, `group_type`, `relation` (`"group"` when the
item is the group, `"content"` when it is content in it), `member` (the viewer
is an active member) and `roles` (every role name of the group's type the
viewer holds there, by the rule item access uses, the anonymous floor
included). `item` is `None` when the decision is about a type alone, such as
a create form outside any group.

**The contract.** A decision must be a function of the viewer, the type, the
field, the operation and the `item` block, and of nothing else. No separate item
id and no field value is sent (when the item is itself a group, its entry
names the group id, which is the item's id), so a decision keyed on anything
but the block is outside the contract; the kernel
caches each answer under the viewer, the type, the field, the operation and a
hash of the block, and a decision that read anything else could be served to
the wrong item. When the group facts cannot be read the block is sent with
`groups: []`, so a rule that needs a group role denies.

`item` is optional with a serde default: a plugin built before it existed
still parses the input. A field a plugin leaves out of its result is
`NoOpinion`, which the kernel treats as visible; any `Deny` wins. A field of a
person's profile that the site keeps from the viewer is not asked about: a plugin
can hide a field that the site opened and not open one it keeps.

**No answer is not "no opinion".** "Visible" is what the kernel makes of a plugin
that answered and said nothing of a field. Only the plugin knows which fields it
guards, so when it cannot be asked the kernel hides all of them:

- **An enabled plugin that implements this tap and did not load** (its module is
  missing or broken, its manifest does not parse or was refused, two directories
  hold it) hides **every field of every type** from everyone but administrators,
  for viewing and editing, until it is repaired or disabled and the server
  restarted. Titles, addresses, authors and dates stay. On a network it does so on
  the sites that run the plugin. The kernel reads whether the plugin implements the
  tap from its manifest, else from what it stored when the plugin last loaded, and
  when neither says so it assumes it does.
- **A plugin that fails while answering** (it traps, runs out of time or memory, or
  returns nothing readable) hides every field for the rest of that request, those
  asked about elsewhere on the page included. The next request asks again.

Saving an item meanwhile keeps the values its author cannot see and refuses a
change to one. A person's own profile is no exception: they do not see its fields
either. `/user/profile` still saves their account, leaves the profile's fields as
they are, and says so when a form from before the failure had changed one. The
kernel reads whether a person wants mail itself and asks no plugin, so nobody's
mail goes on or off.

The fields a site adds to its comments follow the same rule, on every page, form and
answer that has a comment, and `public_fields` in a comment tap is then empty. A comment that gives a field a new value is refused meanwhile where a
plugin hears of it by a comment tap, because `public_fields` could not say what
everybody is shown of it. That holds for administrators too. So is every new comment of
a type with a required field that is hidden, from everyone but administrators, and from
them as well where a plugin hears of it; a reference field (to items or tags) is not
in a comment tap, and keeps no administrator from commenting. Both say that comments cannot be taken at the
moment. A comment form that was open when the plugin failed is refused too when
something was typed into such a field, and keeps what was typed.

The words of a comment stay on its pages: like a title, they are shown by
the rules of the comment, and this tap is not asked about them there. What does ask
about `body` leaves them out: listings made with Gather, the item tools, the version
screens and the host functions that give a plugin an item. JSON sent to
`/item/{id}/edit` with another `body` is refused. On a page, a gather whose own filter
reads the `body`, `parent` or `tombstone` of comments goes on listing while a plugin
fails, also where a plugin that hides one of them emptied it before; a filter its reader
fills in, and an order, by one of them is left out. One with a filter that takes its
value from the address lists nothing. A background export of such a gather
may then hold no comments. No cache
keeps a page made without its fields. The static search
index leaves the fields out and gets them back with cron once the plugins answer.
The log says which plugin and why, and **Plugins** (`/admin/plugins`) names it;
`trovato plugin list` gives the reason of one that did not load. So return a result for every input you can parse, and
answer `NoOpinion`, never a panic, for a type you do not know.

See
`plugins/trovato_field_access_ref` for the three rule patterns, including
`group_role_rules`, and [Field tiers per group](groups.md#field-tiers-per-group).

---

## Menus and Permissions

### Registering Routes

<!-- guard: the blog content type example -->

```rust
#[plugin_tap]
fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/blog", "Blog")
            .callback("blog_listing")
            .permission("access content"),
        MenuDefinition::new("/blog/{slug}", "View Post")
            .callback("blog_view")
            .permission("access content"),
        MenuDefinition::new("/admin/blog", "Manage Blog")
            .callback("blog_admin")
            .permission("administer blog")
            .parent("/admin"),
    ]
}
```

A path with a parameter (`:slug`, `*path` or `{slug}`) is a route only and never shows in navigation; only `{uid}`, filled with the viewer's id, becomes a link.

An entry with no parent is in the main menu and one under `/user` is in the account menu. A
site can [rename, move or hide it there](design/menus.md#entries-of-plugins), by the path you
register, so keep that path from release to release. Your routes, their permissions, tabs and
breadcrumbs stay as you declare them. Entries of one weight are drawn in the order you list
them.

### Defining Permissions

```rust
#[plugin_tap]
fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new(
            "create blog content",
            "Allows users to create new blog posts"
        ),
        PermissionDefinition::new(
            "edit own blog content",
            "Allows users to edit their own blog posts"
        ),
        PermissionDefinition::new(
            "administer blog",
            "Full administrative access to blog settings"
        ),
    ]
}
```

<!-- /guard -->

A role holds a permission by its name alone, so a name belongs to one plugin:
the first that declared it on the site. Choose names that say which plugin they
are for (`approve payments`, not `approve`). Another plugin that declares the
name is refused that permission and keeps its others. The log and
`/admin/plugins` ("Declarations dropped at startup") say which plugin was
refused what, and why.

- The name stays the owner's while the owner is disabled, fails to load or is
  gone from the disk, and when it no longer declares the permission but a role
  still holds it.
- Uninstalling the owner (`trovato plugin uninstall <name>`) takes its
  permissions from every role, on hosted sites too, and frees their names.
- A permission of a plugin that ships with Trovato is that plugin's even where
  it was never enabled.
- The kernel's own permissions are no plugin's. Neither are the ones it reads for
  a content type or field of the network's that another plugin or an administrator
  added (`edit page content`, `edit any page`, `view field page body`), for a text format
  (`use full_html`), for a vote kind, or for a moderation workflow
  (`use <workflow> transition <transition>`). A plugin may declare the ones of a
  content type it added itself, and may ask for any of the kernel's in a tool
  without declaring it. (A hosted site's own content types are not looked at: a
  member of one site must not decide what a plugin may declare.)

A shipped plugin's permissions are listed in
`crates/kernel/src/plugin/shipped_permissions.rs`, which also says how to move or
rename one. A test compares the list with what the plugins declare.

For plugins with multiple content types, use the `crud_for_type` helper to generate
standard create/edit/delete permissions matching the kernel's fallback format:

```rust
#[plugin_tap]
fn tap_perm() -> Vec<PermissionDefinition> {
    let types = ["my_article", "my_comment"];
    types.iter().flat_map(|t| PermissionDefinition::crud_for_type(t)).collect()
}
```

### Admin sidebar links and dashboard cards

A plugin's own `/admin/...` page renders inside the kernel's `page--admin.html`,
with the same sidebar and dashboard every kernel admin page gets — filtered to
what the signed-in viewer may actually open. A plugin adds its own entry to
that sidebar and to the `/admin` dashboard through `tap_admin_nav`, the same
shape `tap_menu` and `tap_perm` already use: a declaration collected once at
boot, not queried per request.

```rust
#[plugin_tap]
fn tap_admin_nav() -> Vec<AdminNavDefinition> {
    vec![
        AdminNavDefinition::new(
            "Structure",             // section heading — joins the group of
                                      // this name; any other name joins Extend
            "Groups",                // link text, and the card's title
            "/admin/groups",         // must start with /admin
            "administer groups",     // permission that gates the link and card
        )
        .card("Manage user groups.") // optional: also show a dashboard card
        .with_keywords(["teams", "cohorts"]), // optional: other search words
    ]
}
```

`AdminNavDefinition` is `#[non_exhaustive]`: build it with `new` and the
builders above, never a struct literal, so a field added later never breaks
your plugin's build.

`permission` is display filtering only, exactly like every kernel sidebar
link: a viewer who does not hold it does not see the link or the card, but
the route itself still has to check the permission on every request — the
sidebar never substitutes for that check. Gate the two on the same
permission, as above, so they cannot disagree about who may reach the screen.

A disabled plugin contributes no link and no card. The declaration is read
when the server starts, from the plugins enabled then, so enabling or
disabling a plugin (from `/admin/plugins` or `trovato plugin enable|disable`)
changes its link and card at the next restart, the same moment its routes
appear or go. The permission, by contrast, is checked against the viewer on
every request, exactly as for the kernel's own links.

One declaration feeds every place the administration lists pages, each
filtered to viewers who hold `permission` while the plugin is enabled:

| Where | What the entry becomes |
|---|---|
| Sidebar | a link under its group: the `section` names the group (`Structure`, `People`, …, or `System` for Configuration); any other name joins Extend |
| The group's landing page (`/admin/{group}/overview`) | a tile with the group's icon, the link, and `card_description` as its line when set |
| Dashboard | a card titled `label` linking to `href`, with the Extend icon and `card_description`, when `card_description` is set; without one, the link still gives its group a card for whoever may open it |
| Admin search and the command palette | a result under "Plugins", found by `label`, `section`, `card_description` and `keywords` |
| Breadcrumb and `<title>` of your page and the pages below it | Administration › group › `label` |
| "Who can do this?" | `permission`, and the roles that hold it |

A plugin link shows its group's icon and a plugin card the Extend icon. A
plugin cannot yet declare an icon of its own, a status line (the one
sentence of state a kernel tile shows, such as "3 comments waiting for
moderation") or a main action (the filled button beside a landing page's
heading); `tap_admin_nav` is unchanged.

Write `label` and `card_description` in English. The
administration shows them through its translation table, so a site that
translates them sees them in the admin language. Write the page itself the
same way as a kernel page (`docs/admin/design.md`): one `h1`, an intro
sentence, and the form and table patterns.

Admin search (`/admin/search` and the command palette) finds the entry by
its label, its section, its card description and its keywords, and lists it
under "Plugins", for the same viewers who see the link. `keywords` is for a
word a viewer might search by that never appears in the other three, written
in English like them. Each keyword is trimmed; at most 20 are kept, each at
most 255 bytes, and a blank or longer one, or any past the twentieth, is
dropped with a warning while the entry itself is kept. The plugins page's row for the plugin is also found by
the plugin's name and description, for whoever may manage plugins.

`href` must be the plugin's own path below `/admin/` (`/admin/groups`, not
`/administrator` or `/admin/../groups`: no empty, `.` or `..` segments, encoded or
not, and no backslash), and distinct from every kernel link, every prefix a
kernel link already highlights for (Categories owns `/admin/structure/tags`),
and every other plugin's declared href. A declaration that breaks any of these
is dropped (logged, not fatal) rather than sending the viewer somewhere else or
shadowing an existing screen.

For the admin page itself to pick up the kernel's chrome, serve it from a
`tap_page` route under `/admin` and answer with `ApiResponse::themed(title,
body)`, the same way any themed plugin page does. Gate the route on the same
permission the link declares:

```rust
#[plugin_tap]
fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", "/admin/groups", "groups_admin")
            .title("Groups")
            .permission("administer groups"),
    ]
}

#[plugin_tap]
fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "groups_admin" => ApiResponse::themed("Groups", "<p>…manage groups here…</p>"),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}
```

List the tap in the plugin's info file next to the others, or the kernel never
calls it:

```toml
[taps]
implements = ["tap_perm", "tap_menu", "tap_page", "tap_admin_nav"]
```

A page is an admin page when its path starts with `/admin`
(`ThemeEngine::is_admin_path`, the rule the kernel already uses to pick
`page--admin.html` and to theme an admin error page). Any such page, kernel or
plugin, gets the sidebar; a plugin page elsewhere does not.

---

### Serving a Request Directly (`tap_page`), and Accepting a File

A `MenuRoute` with `handler_type = "route"` and a `callback` is a **page for a
browser** (HTML, a form post, a redirect, a download): the kernel dispatches the
request straight to your plugin's `tap_page`, with the method, path, query,
params, body and caller already resolved. It is not how a plugin exposes an
operation to a machine: that is a tool, declared in `tap_tools` (see
[Exposing an operation as a tool](#exposing-an-operation-as-a-tool)). A route
declared with `handler_type = "api"` is dropped at startup, with the reason
shown on `/admin/plugins`.

```rust
#[plugin_tap]
fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("POST", "/my-plugin/upload", "upload_logo")
            .title("Upload a logo")
            .permission("create my_article content"),
    ]
}

#[plugin_tap]
fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "upload_logo" => upload_logo(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}
```

**Two plugins may declare the same route shape.** A shape is the method and
the path with every parameter blanked: `GET /group/:id` and `GET /group/:slug`
are one shape, and so are `/files/{*rest}` and `/files/{*path}`. A catch all
and a parameter at one place (`/files/:id` beside `/files/{*rest}`) are two
shapes that axum refuses to register side by side, so the one registered
second is skipped, never served. The kernel registers one route per shape and
picks the plugin per request:

- on a site's own host, the plugin that runs on that site;
- on the main site, the first by plugin weight, then name, among those
  the main site runs (a `site_choice` or `operator_assigned` plugin runs
  there only once enabled for the main site, `default`);
- elsewhere (`header` mode, a single site), the first by plugin weight, then
  name, among those enabled.

Each plugin is handed the parameters under the names it declared, so the
plugin that wrote `:slug` reads `request.params["slug"]` whichever name the
route was registered with. If both run on one site the first by weight, then
name, serves, and the kernel logs a warning naming both, once per site and
shape. `trovato site plugin enable` and the network admin screen's assign
refuse to put a plugin on a site where another enabled plugin already serves
one of its shapes, naming that plugin and the path; a policy change (making
one of them `required`, say) can still put both on one site. One plugin
declaring one method and shape twice keeps the first. A parameter name a path
already used earlier is registered numbered (`/pair/:left/:id` beside
`/pair/:id` is registered `/pair/{id}/{id_2}`), and each plugin still reads
the names it declared. A path with an empty or stray brace (`/x/:`, `/x/{}`)
is skipped as malformed.

A route the kernel itself answers (`GET /user/login`, say, or any method at a
kernel path) is skipped, as is one axum refuses beside the gather, feed and
owned vocabulary routes or the other plugin routes. Each method is checked on
its own, so a gather's `GET /trips` leaves a plugin's `POST /trips` served,
and a catch all is the kernel's only when the kernel answers deeper paths
too: a kernel `/item/{id}` keeps `/item/a`, and a plugin's `/item/{*rest}`
serves `/item/a/b`. The server starts, the kernel's route wins, a warning is
logged once, `/api/openapi.json` leaves the route out, and
`trovato plugin list` lists the route under "Plugin routes not served" with
the reason (with the site, when a gather only that site owns is in the way).
No route a plugin declares can stop the server.

CSRF is already enforced before your tap runs: a state-changing method needs
an `X-CSRF-Token` header or a `_token` field (multipart or form-urlencoded),
unless the caller authenticated with an `Authorization: Bearer` token. The
body size cap (`MAX_REQUEST_BODY`, the 8 MiB plugin I/O ceiling) applies to
this case exactly as it always has, because `request.body` still crosses the
WASM boundary.

`request.csrf_token` is a stand in, not yet a token. Write it into the page
verbatim (escaping is fine, hashing or splitting is not); when the page is
served the kernel replaces it with one real, single use token, and only then
opens the session. A page that never writes it mints no token. A stand in
in a response header or a redirect location is left as is.

**A file in the form is different.** When the request's `Content-Type` is
`multipart/form-data`, the kernel parses it itself before dispatch: every part
carrying a filename is stored through the same `FileService` `/file/upload`
uses — the same size limit, MIME allowlist and magic-byte check — and handed
to you in `request.files: Vec<UploadedFile>` as an id and metadata, never raw
bytes. The form's other fields arrive in `request.body`, re-encoded as a JSON
object, so `request.json::<T>()` works the same whether the caller posted JSON
or a multipart form. A field name sent once is a JSON string; a name sent more
than once is a JSON array of strings in arrival order; a name ending in `[]`
is always an array, even with one value. Read a field that may repeat as a
`serde_json::Value`, or an untagged enum of a string and a list.

```rust
fn upload_logo(request: &ApiRequest) -> ApiResponse {
    let Some(upload) = request.files.first() else {
        return ApiResponse::error(400, "no file uploaded");
    };
    // The id is what a File field holds. Attaching it through `save-item` is
    // what promotes the file out of `Temporary` — do not touch file storage
    // yourself, there is no host call for it and this is why.
    match host::save_item(&serde_json::json!({
        "id": request.params.get("id"),
        "fields": { "field_logo": upload.id },
    })) {
        Ok(Some(item)) => ApiResponse::json(&serde_json::json!({ "item_id": item.id })).unwrap(),
        Ok(None) => ApiResponse::error(404, "item not found"),
        Err(code) => ApiResponse::error(500, &format!("save failed: {code}")),
    }
}
```

A file your route stores but never references from an item stays `Temporary`
and is removed by the kernel's temporary-file cleanup — a plugin cannot leak
storage by accepting an upload nobody attaches.

### Serving a Form

A `tap_page` page that takes input should not write its own `<form>`. Put the
form in `ApiResponse::form` and the kernel builds, draws and checks it, the
same way it does its own forms: `FormService::build` mints the token, runs
`tap_form_alter` and saves the form's state for this visitor, the site's form
templates draw it after your body, and a submission is checked before your
callback hears of it.

```rust
const FORM_ID: &str = "my_plugin_feedback";

fn show(_request: &ApiRequest) -> ApiResponse {
    ApiResponse::themed("Feedback", "<p>Tell us what you think.</p>").with_form(
        serde_json::json!({
            "form_id": FORM_ID,
            "elements": {
                "message": {"type": "textarea", "rows": 6, "title": "Message", "required": true},
                "mood": {"type": "select", "title": "Mood",
                         "options": [["happy", "Happy"], ["sad", "Sad"]]},
                "send": {"type": "submit", "value": "Send", "weight": 10}
            }
        }),
    )
}

fn submit(request: &ApiRequest) -> ApiResponse {
    // Set only for a submission that passed every check.
    let Some(message) = request.form_value("message") else {
        return show(request);
    };
    // ... act on `message` ...
    ApiResponse::themed("Thank you", "<p>Received.</p>")
}
```

The form value has the shape `tap_form_alter` receives: a `form_id`, and
`elements` keyed by input name, each with a `type` (`textfield`, `textarea`,
`select`, `checkbox`, `checkboxes`, `radio`, `hidden`, `input` with an
`input_type`, `submit`, `markup`, `fieldset`) and optional `title`,
`description`, `default_value`, `required`, `weight` and `attributes`. The
form itself may carry `title`, `description`, `attributes` and an `action`.

- **The `form_id` starts with your plugin's name and an underscore**
  (`my_plugin_feedback`); any other id is refused with a 502 and a warning in
  the log. That keeps a plugin from serving, or having submitted as, a form of
  the kernel's or of another plugin.
- **The action** defaults to the path the page was served on. It may name
  another `api` route of your plugin (the Book screens post
  `/admin/structure/books/create` from `/admin/structure/books`). It must be a
  path on this site.
- **A submission** (a form-urlencoded POST carrying the form's
  `_form_build_id`) is checked by the kernel: the `_token`, that the form was
  served to this visitor by your plugin, that every `required` input has a
  value, then `tap_form_validate`, yours and every other plugin's. A bad token
  is a 403 and an unknown or foreign form a 400, and your callback is not
  called for either.
- **A submission that passes** reaches your callback with
  `request.form_values`: the inputs the form rendered and nothing else, each
  name once, a string or an array of strings. `request.form_value(name)` reads
  one. Once your callback answers with a status below 400, the kernel
  dispatches `tap_form_submit`.
- **A submission that fails** never reaches your callback. The kernel calls
  your plugin again for the page the form was served on, with the same method,
  path, params and query, and shows the form there with the errors and what
  the visitor typed, under 422. Your own rules go in `tap_form_validate`
  (declare it in `[taps] implements`), returning
  `{"errors": [{"field": "message", "message": "..."}]}` for your `form_id`
  and `{}` for any other.
- **Without a build id** a POST is handled exactly as before: the `_token`
  field or header is checked and your callback gets the raw `request.body`
  with `form_values` unset. A callback that only acts on `form_values` can
  answer such a post with the form.

A plugin form takes no file input: a `multipart/form-data` post is handled
as described above for files, with `form_values` unset. An unthemed response
may carry a form too; it is then served as HTML. A
themed body may also be a render tree (`render::markup(...)` and friends,
serialized): the kernel draws it with the theme's element templates rather
than showing the JSON, as it does for `tap_item_view` output.

`ApiResponse::form`, `ApiResponse::with_form`, `ApiRequest::form_values` and
`ApiRequest::form_value` were added in 0.106.0 (B83b). Each is optional,
so a plugin built before them is unchanged.

### Your Page in the Visitor's Language

Write a page's words in English. On a site with more than one language the
kernel translates the interface text you hand it into the language the page
is served in (`/it/contact` is Italian), through the same catalog and the
same lookup its own words use; you call nothing. What it translates:

- **The title of a themed page**, `ApiResponse::themed("Contact", ...)`: the
  `<title>` and the page heading. On an admin path it is the viewer's admin
  language.
- **The words of a form you return in `ApiResponse::form`**: every element's
  `title`, `description` and `placeholder`, a submit's `value`, the option
  labels of a `select`, `checkboxes` or `radio`, and the form's own `title`
  and `description`.
- **Validation messages**: the "is required" message the kernel writes for an
  empty required input (with your input's title translated in it), and every
  `message` your `tap_form_validate` returns.

Your English string is the msgid, exactly as written; a string the catalog
has no translation of is shown as you wrote it. Write each one as a whole
sentence, never one built with `format!` from pieces, or the catalog cannot
hold it: a value filled into it (`"Your name is longer than 100
characters."`) makes a different msgid for every value.

What the kernel never translates is the site's data. A title made of an
item's title, a group's name or anything a visitor typed is shown as it is
only when you say so: `ApiResponse::themed(&group_name, body)
.with_data_title()`. Option labels that are data are marked with
`"data_options": true` on the element, as on the kernel's own forms. The body
of your page is your own HTML and is served as you wrote it, as are status
messages (`with_message`), which the kernel shows as plain text.

**Shipping your strings.** A translator works from the gettext template
`translations/trovato.pot`, which `scripts/extract-pot.pl` writes from the
source tree. It picks up a plugin's `ApiResponse::themed("...")` and
`themed_with_status(n, "...")` titles, its menu routes' `.title("...")`, and
the `"title"`, `"description"`, `"placeholder"` and submit `"value"`
literals of the forms it describes in JSON, and every `const` string in a
module named `s` (`mod s { pub const GROUPS: &str = "Groups"; }`), for every
`plugins/trovato_*` plugin in this repository. A sentence the extractor
cannot see as a literal in one of those places, such as a validation message
your `tap_form_validate` returns, goes in `mod s`. A plugin outside the tree
ships its own `.pot` or `.po` beside it; a site loads the Italian one with
`trovato locale import --language it it.po`, into the one catalog every
string of the site is looked up in. There is no catalog per plugin.

The automatic title translation and `ApiResponse::with_data_title` were added
in 0.108.0 (B397), for a plugin whose manifest declares `api_version =
"0.108"` or later. A plugin built for an earlier API keeps working and has
its titles shown as written: it had no way to mark a title made of the
site's data.

### Which Language Is This Page In

Your own HTML, a date you format or a query for the visitor's words may have to
know the language. The kernel has already chosen it, from the address, the
visitor's session and the browser's languages; never read it back out of the path
or a header. There are two ways in, and they always agree:

- **`request.language` on your routes**: the code (`Some("it")`) of the language
  the request is served in.
- **`host::request_language()` in any tap**, with `request-context` in
  `host_interfaces`: the `language`, the `prefix` a local link in it starts with
  (`/it`, or nothing for a language served without one), the site's `default`
  and its `languages` in the order the site lists them.

```toml
[capabilities]
host_interfaces = ["request-context"]
```

```rust
#[plugin_tap]
fn tap_item_view(item: Item) -> String {
    let page = host::request_language();
    let label = if page.language == "it" { "Prenota" } else { "Book" };
    format!(
        "<a href=\"{}/booking/{}\">{label}: {}</a>",
        page.prefix,
        item.id,
        escape_html(&item.title),
    )
}
```

Both are the page's `<html lang>`, except under `/admin`: an administration page
is in the language its administrator chose for administration, and your plugin is
told the one the address, the session and the browser ask for. Outside a request (a timer, a queue worker,
cron) there is no page: `language` is the site's default and `prefix` is empty.
Addresses under `/api/` are in the default language too.

`tap_item_view` receives the item as its reader sees it: on a page under `/it/`
an item with an Italian translation arrives with the Italian title and fields,
without the fields that reader may not see. `item.language` is still the
language the item was first written in. So show those words, and never look
other items up by them: a query for the items whose `field_series_title` is the
one you were given finds none on an Italian page, as they are stored in their
original language. Look up by `item.id`, or by the stored value. `host::get_item` and the other item
calls give the stored item, and `host::list_translations` its translations.

Added in 0.108.0 (B525).

### Showing a Status Message

A `tap_page` answer can carry status messages for the visitor: "Subscribed.",
"Nothing was sent: the list is closed." The kernel shows them once, in the
theme's `messages` block, where its own "Saved." messages go, on the next page
it renders for that visitor. A themed answer is that page; an unthemed one (a
JSON endpoint a script calls, a page you serve raw) leaves them for the page the
visitor opens next.

```rust
use trovato_sdk::types::StatusMessage;

fn subscribe(_request: &ApiRequest) -> ApiResponse {
    // ... act ...
    ApiResponse::themed("Newsletter", "<p>Thank you.</p>")
        .with_message(StatusMessage::status("You are subscribed."))
}
```

`StatusMessage::status`, `::warning` and `::error` pick how it is shown (an
error interrupts a screen reader; the others do not). The text is plain text:
the kernel escapes it, and a `{name}` in it is shown as written, not filled in.
In the response JSON the field is `messages`, a list of `{"level", "text"}`;
an unknown or missing level is `status`.

`ApiResponse::messages`, `ApiResponse::with_message`, `StatusMessage` and
`MessageLevel` were added in 0.106.0 (B85b). The field is optional, so a
plugin built before it is unchanged.

### Request and Response Headers

A route names the request headers it needs, and receives those and no others:

```rust
MenuRoute::route("POST", "/shop/webhook", "webhook")
    .request_headers(["Stripe-Signature"]),
MenuRoute::route("GET", "/shop/catalogue", "catalogue")
    .request_headers(["Accept-Language"]),
```

`request.headers` holds the declared names the request carried, keyed by
lowercase name; `request.header("Accept-Language")` reads one whatever its
case. A header sent more than once arrives as one value joined with `, `, and a
value that is not UTF-8 is left out. A route that declares nothing gets an
empty map. The kernel lowercases the names when the routes are registered and
refuses, with a warning naming the plugin, the route and the header, any name
that is not a valid header name, any past the first 16, and `cookie`,
`authorization` and `proxy-authorization`, which never reach a plugin. Reading
a header changes nothing about CSRF: a state changing request still needs its
token or a bearer token.

A response may set headers from this list, and only these:
`cache-control`, `content-disposition`, `content-language`, `etag`, `expires`,
`last-modified`, `link`, `retry-after`, `vary`, `x-robots-tag`.

```rust
ApiResponse::with_status(200, csv)
    .content_type("text/csv; charset=utf-8")
    .with_header("Content-Disposition", "attachment; filename=\"orders.csv\"")
```

Any other name (`set-cookie`, `location`, `content-type`, `content-length`, the
security headers the kernel sets) is ignored and logged once. A value holding a
line break or another control character is dropped with a warning. A themed
response ignores `content-disposition`. `cache-control` is a ceiling the
kernel only tightens (`docs/deployment/cdn.md`, "A plugin's own
`Cache-Control`"): only allowlisted directives that parse are kept, a request
carrying the session cookie or an `Authorization` header, a method other than
`GET` or `HEAD`, or a response that sets a cookie gets `private, no-store`
instead, and contradicting directives are tightened (`public, private` becomes
`private`). A page that renders no form and sets no status message opens no
session and sets no cookie, so its `cache-control` survives.

A response may redirect. `ApiResponse::redirect(location)` answers 303, and
`redirect_with_status(location, status)` takes 301, 302, 303, 307 or 308. A
location is a path on this site starting with one `/` (not `//`, not `/\`), or
an absolute `https://` URL with a host; `http://` only when the site's own URL
is `http://`. No whitespace or control character anywhere. Anything else, or a
location with any other status, is served as 500 and logged with the plugin's
name, never followed. A redirect ignores the body, `theme`, `title` and `form`,
and keeps its status messages for the page the visitor lands on.

POST then redirect, the shape a checkout takes:

```rust
fn start_checkout(request: &ApiRequest) -> ApiResponse {
    // The kernel checked the CSRF token before this ran.
    let session_url = create_provider_session(request); // https://pay.example.com/...
    ApiResponse::redirect(session_url)
        .with_message(StatusMessage::status("Taking you to the payment page."))
}
```

`MenuRoute::request_headers`, `ApiRequest::headers`, `ApiRequest::header`,
`ApiResponse::headers`, `ApiResponse::location`, `ApiResponse::with_header`,
`ApiResponse::redirect` and `ApiResponse::redirect_with_status` were added in
0.107.0 (B489). Every field is optional, so a plugin built before them is
unchanged.

### Escaping HTML

Anything a visitor or an editor typed goes through `render::escape_html`
(also `trovato_sdk::escape_html`) before it lands in HTML your plugin writes
itself: the kernel does not sanitize a `tap_page` body or a view tap's string.
It replaces `&`, `<`, `>`, `"` and `'`. Added in 0.106.0 (B83b); before it
each plugin carried its own copy.

---

## Database Operations

The `db` calls work on the plugin's own tables: the ones its migrations
create, and any it lists in `db_tables`. Each call is checked against that
allowlist. The kernel's tables are closed to plugins (`-16`), and a manifest that
lists one does not load
([plugin-capabilities.md](plugin-capabilities.md#kernel-tables)). Content does not go through `db`. Read it with
[Queries](#queries), and write it with `host::save_item` and
`host::save_translation`, which decide access, fire the item taps and keep the
item cache right. A `db` write to `item` would do none of that.

### Structured Calls

```rust
use trovato_sdk::host::db;
use serde_json::json;

// Read: `where` is a map of equalities here.
let rows = db::select(&json!({
    "table": "my_votes",
    "columns": ["item_id", "score"],
    "where": {"voter": voter},
    "order": [{"column": "score", "direction": "desc"}],
    "limit": 10
}))?;

// Insert one row; the row comes back.
let row = db::insert("my_votes", &json!({"item_id": id, "voter": voter, "score": 1}))?;

// Update and delete take a map, or an array of conditions, ANDed.
let changed = db::update(
    "my_votes",
    &json!({"score": 0}),
    &json!([{"field": "voter", "op": "=", "value": voter},
            {"field": "score", "op": ">", "value": 5}]),
)?;
let removed = db::delete("my_votes", &json!([{"field": "voter", "op": "in", "value": ["a", "b"]}]))?;

// Insert, or update on a conflict over the key; the row comes back.
let row = db::upsert(
    "my_votes",
    &json!({"item_id": id, "voter": voter, "score": 3}),
    &json!({"target": ["item_id", "voter"]}),   // "update": [cols] to narrow the set
)?;

// Up to 500 rows in one statement: all or none (-82 over the bound).
let written = db::insert_many("my_votes", &rows_to_write)?;
```

A condition's `op` is one of `=`, `!=`, `<`, `<=`, `>`, `>=`, `in`, `not_in`,
`is_null` or `is_not_null`. An empty `where`, an unknown op or an empty `in`
list is refused with `-14`, so none of them can turn into "every row". Values
bind as their JSON type, and a string binds as text; a string compared with or
stored into a column that is not text (a `uuid`, a number, `jsonb`) is cast to
the column's type, so `{"id": "0193..."}` finds a row by its `uuid` key.

On a hosted network, a table whose rows each belong to one site is listed in
`[capabilities] site_tables`, and on a site's own host every structured call
over it reads that site's rows only and stores that site; so does every call
over the kernel's per site tables. Raw SQL naming such a table is refused
there (`-16`). See [plugin-capabilities.md](plugin-capabilities.md#site_tables).

To count, sum or group your own rows, use `host::query` with `group_by` and
`aggregates` ([Queries](#queries)) rather than raw SQL.

### Several writes at once

`db::batch` commits up to 50 writes on your own tables together or not at all.
Each op is an `insert`, `update`, `delete` or `upsert` taking what its single
call takes, and passes the same checks before anything runs. An `update` also
takes `add`, a map of column to integer written as `col = col + n` (negative
subtracts), and an `update` or `delete` with `"guard": true` rolls the whole
batch back when it matches no row. The result has one entry per op: the row for
an insert or upsert, `{"rows": n}` otherwise.

Reserving part of a refundable balance, only if that much is left:

```rust
let batch = db::batch(&[
    json!({"op": "update", "table": "pay_payable", "guard": true,
           "add": {"refundable_minor": -amount},
           "where": [{"field": "id", "op": "=", "value": payable},
                     {"field": "refundable_minor", "op": ">=", "value": amount}]}),
    json!({"op": "insert", "table": "pay_refund",
           "data": {"id": refund_id, "payable": payable, "amount_minor": amount}}),
]);
match batch {
    Ok(_) => { /* reserved, and the refund row is written */ }
    Err(host_errors::ERR_DB_GUARD_UNMATCHED) => { /* less than `amount` was left */ }
    Err(host_errors::ERR_DB_CONSTRAINT) => { /* this refund id was already recorded */ }
    Err(code) => { /* any other host error */ }
}
```

Two requests reserving at once cannot overspend: the second update waits for
the first to commit, then checks the balance that is left. With 1,000 left,
reservations of 600 and 600 let one through, while 400 and 400 both fit.

Ops cannot refer to one another's results, so a row whose id a later op needs
gets an id the plugin made itself, such as a UUID. More than 50 ops is `-82`,
a malformed op, an empty array, or an `update` with neither `set` nor `add`, the
same column in both, or a delta that is not an integer, is `-14`. A table outside
your allowlist is `-16`, and a bad name `-15`. Each statement has the
[limits](#limits-on-what-a-call-reads-and-waits) a single call has, and the batch is rolled back past 15 seconds in all
(`-12`). The answer comes back through the same 256 KiB output buffer as an
`insert`'s, so a batch whose answer would not fit is rolled back and answers `-82`;
keep returned rows small. There is no raw SQL in a batch.

### Limits on what a call reads and waits

Every statement of a `db` call, raw or structured, runs under these limits. The
operator can change them ([INSTALL.md](../INSTALL.md#plugin-limits)).

| Limit | Default | Past it |
|---|---|---|
| Rows a statement returns | 10,000 | `-89`, `ERR_DB_RESULT_TOO_LARGE` |
| Bytes a statement returns, counted as what PostgreSQL sends or as the JSON your plugin gets, whichever is more | 16 MB | `-89` |
| Wait for a lock | 2 seconds | `-12`, `ERR_SQL_FAILED` |
| Time a statement runs | 5 seconds, not a setting | `-12` |

You get all the rows or the error, never the first 10,000. The rows a write
returns count too: a structured insert or upsert, a `RETURNING`, and each
statement of a `batch`, whose whole answer has the same number of bytes. The write
is rolled back. `rows affected` is not limited. The output buffer of the SDK is
smaller than 16 MB (256 KiB, and `-103` when it is full), so most plugins meet
that first.

Read a long table a page at a time, starting after the last row you have. A
`select` with a `limit` works while one page is enough; for more, compare the
sort key in raw SQL, as `trovato_series` and `trovato_book` do:

```rust
"SELECT id, name FROM my_table WHERE id > $1 ORDER BY id LIMIT 500"
```

The log line `plugin query refused` names the plugin, the limit and the
statement.

A statement of a plugin's migration has 30 minutes. `SET` in a migration lasts
until the plugin's migrations end, and no longer.

### Raw SQL (Requires `raw_sql`)

`raw_sql = true` under `[capabilities]` lets a plugin send its own SQL over its
own tables and other plugins', with no viewer, stage or language. The kernel's
tables are closed to it as they are to the structured calls. Keep it for what the
structured calls and `host::query` cannot express: recursive CTEs, window
functions, extension operators, locking reads.

A statement may call only the functions
[plugin-capabilities.md](plugin-capabilities.md#functions-raw-sql-may-call) lists:
the aggregates, the text, number, date, array and JSON functions, text search,
`generate_series`, `unnest` and the `_xact_` advisory locks among them. Any other
call is refused with -11, and the log names the function.

The admin plugin listing marks every plugin holding it and boot logs one line
naming them all; [plugin-capabilities.md](plugin-capabilities.md#raw_sql) is
what to tell an administrator the grant means.

```rust
let rows = host::query_raw("SELECT * FROM my_table WHERE name = $1", &[json!("Example")])?;
let affected = host::execute_raw(
    "UPDATE my_table SET counter = counter + 1 WHERE id = $1",
    &[json!(id)],
)?;
```

A statement that lists content from `item` says `kind = 0`: the indexes that serve
listings hold no translations, and PostgreSQL uses one only where the statement
itself leaves them out.

A plugin that lists items it found with `query_raw` must filter them before it
shows a title, a link or a count: pass the ids to
`host::visible_items(&ids, "view")`, which returns the ones the current viewer
may open, in the order given (at most 1,000 ids per call; declare `item-api`).
`trovato_series` and `trovato_book` are the examples.

**On a site's own host, your statement is scoped to the site.** A hosted install
serves many sites by host name. When a request arrives on a site's own host, the
kernel parses each raw statement and adds the site's predicate to every table
that holds site rows (the kernel's per site and site tagged tables, the four
plugin site content tables, and the tables your manifest lists in
`site_tables`) before it runs, so a statement written with no thought of sites
reads and writes only that site's rows: `SELECT ... FROM item i JOIN my_note n
ON ...` sees the site's `item` and `my_note` rows only, and an `INSERT` stores
the site's `tenant_id` whatever it names. Off a site's host (a single site, cron,
the main site) the statement runs exactly as written. What to know:

- A `LEFT JOIN` keeps its outer rows; a subquery, CTE, `UNION` branch and
  `EXISTS` are each scoped on their own.
- `ON CONFLICT` must name its columns, and the kernel adds `tenant_id` to them,
  so a conflict on a primary key alone (which has no `tenant_id`) fails there;
  conflict on a unique key, which the kernel widens with `tenant_id` for a table
  you declare in `site_tables`. The three plugin site content tables are keyed by
  their item, and their target is left as you wrote it.
- An `UPDATE` that sets `tenant_id` is refused. An `INSERT` needs a column list.
- A write to `book_page`, `editing_lock` or `doc_ingest_status` for an item that is another site's is refused with
  `item-access-denied` and rolled back.
- A statement whose shape cannot be scoped is refused with `table-not-declared`
  (the host log has the statement and the reason), never run unscoped (a `TABLE x` is rejected earlier, with `ddl-rejected`): a
  `FULL JOIN` or an outer join with `USING` over a scoped table, a table used
  as a function, `ts_stat`, `item_search_vector`, `group_stats`,
  `group_membership_role`, `tool_invocation`, `erased_account`, `audit_network_actor`, a write to `audit_log`, a column alias list on a scoped table, an `INSERT ... SELECT *`, `ON CONFLICT ON
  CONSTRAINT`, and a write to `item_unique` or `item_reference`.

### The static search index: queue what you change

The site's static search index (Pagefind, under `/pagefind/`) is updated item by
item. Each change to what an item's search page is built from queues that item,
and the next cron run rewrites only the queued items' part of the index.
Nothing polls for changes, so a change that queues nothing is never seen.

**Writes to items, comments and URL aliases are queued by the database.**
Triggers on the `item`, `comment` and `url_alias` tables queue the item a write
changes, in the write's own transaction. That holds for `host::save_item`, the
kernel's services and a plugin's raw SQL alike. A write that commits is
queued, and one that rolls back is not.

```rust
host::execute_raw(
    "UPDATE item SET fields = jsonb_set(fields, '{field_rating}', $1) WHERE id = $2::uuid",
    &[json!(rating), json!(id)],
)?;
// Queued already: nothing more to do.
```

**The rule:** when your plugin changes something else that decides what an
item's search page holds, call `host::search_index_enqueue` afterwards with the
ids of the items it affects. The usual case is data of your own that your
`tap_field_access` reads: the index is built as the anonymous visitor, so a
change to which fields that visitor may see changes the page.

```rust
host::execute_raw("UPDATE my_plugin_field_embargo SET lifted = true WHERE item_id = $1::uuid", &[json!(id)])?;
host::search_index_enqueue(&[id.as_str()])?;   // Ok(rows queued)
```

* Queuing twice is harmless. Queuing an item that is not searchable (a draft, a
  workspace item, one anonymous visitors cannot see) is also harmless: the
  updater takes it out of the index or leaves it out.
* It needs the `db` host interface and takes up to 10,000 ids per call. An id
  that is not a UUID is `-14` (`ERR_PARAM_DESERIALIZE`), and more than 10,000
  ids is `-82` (`ERR_DB_BATCH_TOO_LARGE`).
* The queue row records the reason as `plugin:<your plugin name>`, so an
  operator can see who queued what.

Without the call, such a change reaches search only at the next full rebuild.
That happens after compaction or when an operator runs `trovato search
rebuild`, which may be days away.

---

## Caching

The WIT declares a `cache-api` interface (get, set and invalidate by tag), but
the SDK has no binding for it yet, so a plugin cannot call the kernel cache
through `trovato_sdk::host`.

### Sites: cache, variables and jobs follow the request

On an install that serves many sites by host name (`TENANT_RESOLUTION_METHOD=host`,
see [`docs/deployment/hosted-tenancy.md`](deployment/hosted-tenancy.md)), a
plugin's cache entries, its variables and the jobs it queues are scoped to
the site of the request it is serving, with nothing for the plugin to do. A
`cache-api` key or tag set while serving one site is never read or cleared
while serving another. A variable set while serving a site is that site's;
reading it while serving the site gives the site's own value, else the
network's. A job queued while serving a site records that site
(`plugin_queue.tenant_id`), and its `tap_queue_worker` runs on it: its
item, query, cache, variable and database calls read and write that site,
exactly as the request that queued it did. Timers are the exception: a
timer is named by plugin and name across the whole install, so two sites
setting a timer of the same name set the same timer, and it fires network
wide, until timers are per site. The worker is not told its site in the payload; it does not need to be,
since every call it makes is already scoped. A job queued from `tap_cron`, on the main
site or on a single site install names no site and runs network wide, as
before. On a single site nothing changes: the keys, rows and payloads are
the ones every earlier release wrote.

---

## Inter-Plugin Communication

### Calling Another Plugin

```rust
// Check if plugin exists
if host::plugin_exists("other_plugin") {
    // Invoke a function: the payload and the answer are JSON strings,
    // and an error is a String
    let result: String = host::invoke(
        "other_plugin",
        "some_function",
        &json!({"key": "value"}).to_string(),
    )?;
}
```

A function reached through `invoke` can ask which plugin called it:

```rust
// Refuse everyone but the payments plugin.
if host::invoke_caller().as_deref() != Some("payments") {
    return Err("refund is only for the payments plugin".to_string());
}
```

`invoke_caller` is the direct caller, so in a chain from A to B to C, C sees B.
It is `None` in a tap the kernel dispatched, and the caller's name in a tap
reached through `invoke`. The kernel sets it: nothing the caller sends changes it.

---

## Providing a backend: provider slots

A plugin can stand in for a named kernel backend, a **slot**, when the operator
chooses it. The kernel fixes the slot's contract; the plugin offers to fill it
and implements the slot's tap; only the operator's environment setting puts it in
the slot. The first slot is `mail.transport`:

```toml
# my_mailer.info.toml
[taps]
implements = ["tap_slot_mail_transport"]

[slots]
provides = ["mail.transport"]

[capabilities]
host_interfaces = ["http", "logging", "variables"]   # never "mail"
```

```rust
#[plugin_tap]
pub fn tap_slot_mail_transport(request: MailTransportRequest) -> MailTransportResponse {
    // Send it, then answer:
    //   Accepted, Temporary { message } (NOT accepted, may be tried elsewhere),
    //   or Permanent { message } (never going to work).
    // If you cannot tell whether the far end took it, do not answer Temporary:
    // fail (trap), and the kernel retries without trying another provider.
    MailTransportResponse::Accepted
}
```

`plugins/trovato_mail_postmark` is the worked example. A slot's tap is named
`tap_slot_` plus the slot id with dots as underscores. The rules, the modes and
how to add a slot are in [design/slots.md](design/slots.md); how an operator
chooses the mail provider is in [deployment/mail-slot.md](deployment/mail-slot.md).

The second slot is `message.send`, for text messages (SMS or a chat gateway):

```toml
# my_sms.info.toml
[taps]
implements = ["tap_slot_message_send"]

[slots]
provides = ["message.send"]

[capabilities]
host_interfaces = ["http", "logging", "variables"]   # never "db", "mail" or "message"
```

```rust
#[plugin_tap]
pub fn tap_slot_message_send(request: MessageSendRequest) -> MessageSendResponse {
    // request.to is E.164, request.body is plain text of at most 1600
    // characters, request.message_id is stable across retries (deduplicate on
    // it if the vendor can), request.sender is the operator's sender id.
    MessageSendResponse::Accepted { reference: None, message: None }
}
```

The failure rule is mail's. `plugins/trovato_message_twilio` is the worked
example; [deployment/message-slot.md](deployment/message-slot.md) is how an
operator chooses it.

### Sending a text message from a plugin

A plugin that declares the `message` host interface can queue one text message:

```rust
let id = host::message_send("+14155550100", "Your table is ready")?; // the message id
```

The kernel normalises the recipient to E.164, refuses a body that is empty or
over 1600 characters, and enforces the site's daily cap and the recipient's
hourly cap (`MESSAGE_DAILY_LIMIT`, `MESSAGE_RECIPIENT_HOURLY_LIMIT`). Success
means queued: the message worker sends it through the site's provider with
retries, and delivery is not reported back. A refusal is one of
`ERR_MESSAGE_NOT_CONFIGURED` (no provider), `ERR_MESSAGE_INVALID_RECIPIENT`,
`ERR_MESSAGE_INVALID_BODY`, `ERR_MESSAGE_DAILY_LIMIT` or
`ERR_MESSAGE_RECIPIENT_LIMIT` ([plugin-error-codes.md](plugin-error-codes.md));
nothing is queued, and a retry loop on a refusal only fills the log. A provider
plugin must not declare `message`. A recipient over 256 bytes or a body over 6400 bytes is refused before it is read, and the id buffer must hold 24 bytes (`msg-` and up to 19 digits) and lie inside the plugin's memory, checked before anything is queued. The number and the body go to the vendor the
operator chose.

---

## Exposing an operation as a tool

A plugin exposes an operation to machines in exactly one way: it declares a
**tool** in the kernel's registry and answers it in one tap. Every tool reaches
the JSON API (`GET /api/v1/tools`, `POST /api/v1/tools/{name}`), MCP and the AI
Assistant through the same invoker, with the same input validation, permission
check, write policy and audit as a kernel tool. Read
[design/tools.md](design/tools.md) for the whole model.

Two taps, both listed in `[taps] implements`:

```toml
[taps]
implements = ["tap_perm", "tap_tools", "tap_tool"]
```

`tap_tools` runs once at startup, without services, and returns the
declarations:

```rust
#[plugin_tap]
pub fn tap_tools() -> Vec<ToolDeclaration> {
    vec![
        ToolDeclaration::read(
            "shop_list_orders",              // <plugin>_<action>
            "List orders",
            "List the caller's orders, newest first.",
            "view own orders",               // a permission from your tap_perm, or a kernel one
        )
        .output_schema(serde_json::json!({
            "type": "object",
            "properties": {"orders": {"type": "array"}},
            "required": ["orders"]
        })),
        ToolDeclaration::write(
            "shop_cancel_order",
            "Cancel an order",
            "Cancel one of the caller's orders.",
            "cancel own orders",
        )
        .input_schema(serde_json::json!({
            "type": "object",
            "properties": {"order": {"type": "string", "minLength": 1}},
            "required": ["order"]
        })),
    ]
}
```

A declaration is dropped, with its reason listed on `/admin/plugins` and the
site still booting, when the name is not `<plugin>_<action>` (`[a-z][a-z0-9_]*`,
at most 64 characters, starting with your plugin's own name and an underscore),
when it clashes with a kernel tool or another plugin's, when a schema is not a
JSON Schema object that compiles, when the permission is neither a kernel
permission nor one you declare in `tap_perm`, or when a `write` or `destructive`
tool does not declare that it answers `describe`.

`tap_tool` answers one call. Only the invoker dispatches it, with services and
the **caller's real permissions**, after it validated the input against your
schema and checked the permission:

```rust
#[plugin_tap]
pub fn tap_tool(request: ToolRequest) -> ToolResponse {
    match request.tool.as_str() {
        "shop_list_orders" => ToolResponse::output(serde_json::json!({"orders": orders_of(&request.user_id)})),
        "shop_cancel_order" => {
            let order = request.input["order"].as_str().unwrap_or_default();
            match request.mode {
                // Describe changes NOTHING. The summary is what a person reads
                // before deciding to apply the change.
                ToolMode::Describe => ToolResponse::described(format!("Cancel order {order}")),
                ToolMode::Execute => match cancel(order, &request.user_id) {
                    Ok(()) => ToolResponse::output(serde_json::json!({"cancelled": order})),
                    Err(_) => ToolResponse::not_found("no such order"),
                },
            }
        }
        other => ToolResponse::not_found(format!("no such tool: {other}")),
    }
}
```

The request is `{tool, input, mode, user_id, channel, proposal_id}` and the
answer `{ok, output, summary, error}`. A failure carries a kind: `not_found`,
`invalid_input`, `forbidden` or `conflict` reach the caller as that error;
anything else is an internal error whose message goes to the log.

**The write policy is the kernel's, not yours.** A `write` or `destructive`
call runs only for a person in a browser session or a token holding the `apply`
grant; from MCP, the Assistant or any AI channel it is stored as a proposal a
person applies at `/admin/proposals`. Your tool never sees that decision: it
answers `describe` when the kernel stores the proposal, and `execute` when a
person applies it, as that person. Because a describe must change nothing, each
plugin proves it in a test with the SDK's contract helper:

```rust
#[test]
fn the_write_tools_describe_without_changing_anything() {
    assert_tools_describe_without_changing_anything(
        &__inner_tap_tools(),
        __inner_tap_tool,
        |declaration| serde_json::json!({"order": "o-1"}), // a valid input
        || snapshot_of_what_the_tools_change(),            // compared before and after
    );
}
```

Enabling or disabling a plugin adds or removes its tools from the registry
without a restart for a plugin the running server loaded at startup; the
registry's change counter (`PluginTools::change_count`) is what MCP turns into
`notifications/tools/list_changed`.

Replacing a JSON route: a route that served JSON (`ApiResponse::json`) becomes
a tool; a route that served a page (`ApiResponse::themed`, a form, a redirect)
stays a route, served by `tap_page`. The old path of a JSON route may stay only
as a thin adapter declared through the registry.

---

## Letting an assistant configure your plugin

A person can configure your plugin by talking to it. You declare what is
configurable and describe the thing being configured; the model's actions are
**tools** (see above), and **every change the model wants to make becomes a
proposal a person has to apply**.

That last part is the whole design. A write tool is never executed because a
model asked for it. The invoker calls it in `describe` mode to find out what it
would do, records a proposal, and only calls it in `execute` mode when somebody
clicks Apply on a card they have read. Risk on the card comes from the tool's
effect: a `destructive` tool is high risk.

Two Assistant taps, both optional, plus the tools your scope names:

```toml
[taps]
implements = ["tap_perm", "tap_assistant_scopes", "tap_assistant_context", "tap_tools", "tap_tool"]

[capabilities]
# `user-api` so a tool can check the caller's permission at the moment of the
# change, which is where the change happens.
host_interfaces = ["variables", "user-api", "logging"]
```

A tap the manifest does not list is never dispatched, so an exported tap missing
from `implements` is silently dead. The whole example below is
`plugins/test_assistant_scope`.

### 1. Declare what can be configured

`tap_assistant_scopes` runs once at startup, without services. Return a scope per
configurable thing. A scope's `tools` are **names of registered tools**, the
kernel's own or any plugin's:

```rust
#[plugin_tap]
pub fn tap_assistant_scopes() -> Vec<AssistantScope> {
    vec![
        AssistantScope::new(
            "test_widget",                 // machine name, [a-z0-9_]+, unique site-wide
            "Test widget",
            "configure test widget",       // the permission that opens it
            AssistantIdKind::String,       // Item, String or None
        )
        .description("Configure a test widget")
        .prompt("You configure a test widget.")
        .suggestions(["What colour is the widget?", "Make it teal"])
        .tools([
            "test_assistant_scope_read_widget",
            "test_assistant_scope_set_widget_color",
        ]),
    ]
}
```

`id_kind` decides what the `{scope_id}` in `/ai/assistant/{scope}/{scope_id}`
means. `Item` takes a Trovato item id and the kernel checks it exists and is one
of the types in `item_types` — and puts a launcher link on that item's page for
you. `String` takes any opaque string of at most 128 bytes. `None` is a site-wide
scope with no id.

The registry validates each scope and **drops an invalid one with a warning
rather than failing startup**: the scope name must match `[a-z0-9_]+` and be
unique across every plugin, every tool must be registered (so a scope naming a
tool nobody declared, or one whose plugin dropped it, is dropped with the tool's
name in the reason), and there are caps (32 tools, 6 suggestions, an 8 KiB
prompt). Dropped scopes are listed at `/admin/system/ai-assistant`, so check
there first if a scope does not appear.

### 2. Describe what is being configured

`tap_assistant_context` runs when a conversation opens or is reset, with services
and the caller's real permissions. The `snapshot` is the model's whole view of
your domain: write plain labelled lines, current and complete enough that most
questions need no tool call at all.

```rust
#[plugin_tap]
pub fn tap_assistant_context(request: AssistantContextRequest) -> AssistantContext {
    let id = request.scope_id.unwrap_or_default();
    AssistantContext::new(
        format!("Widget {id}"),
        format!("Widget {id} has color {}.", current_color()),
    )
    .link("View widget", format!("/widget/{id}"))
}
```

Keep the whole tap result under the 8 MiB tap output limit
(`PLUGIN_IO_MAX_BYTES`; 64 KiB for a plugin built before B181). A larger one is
replaced with an error, not truncated. The kernel then truncates the snapshot
again to the site's configured cap, at a line boundary, and appends
`[snapshot truncated]`.

### 3. Answer tool calls

Declare the tools in `tap_tools` and answer them in `tap_tool`, as above. The
Assistant adds nothing to them: it calls them through the invoker on channel
`assistant`, a read runs when the model asks, and a write becomes a proposal.
`plugins/test_assistant_scope` shows a read, a write whose `describe` changes
nothing, and a read that fails on purpose, because a tool saying no has to reach
the model as a result rather than ending the turn.

A tool the scope did not name is never invoked. The invoker validates the whole
input against your schema before you see it, and a refusal reaches the model as
the tool's result, so one broken tool does not end a conversation.

### Writing a good scope

- **Name a permission that means something.** It is the gate; an administrator
  passes it, and everybody else needs it plus `use ai` and `use ai assistant`.
- **Prefer reads that answer one question.** A model given one broad tool will
  call it repeatedly; a model given `device_history(days)` will ask for what it
  needs.
- **Make every Describe string name the thing and the change**, including the
  value it replaces: "Assign Amazon tablet (02:00:5e:00:00:04) to Jamie
  (currently Arlo)". That sentence is the entire basis on which a person decides.
- **Refuse in Execute, not only in Describe.** Time passes between the two.
- **Put your launcher where the thing is.** Include the kernel's partial with a
  literal scope from your own template:
  `{% include "assistant/launcher.html" %}` with `scope` (and `scope_id`) set.
  It renders nothing when the assistant is off.

---

## Owned vocabularies

A vocabulary (a category) normally belongs to the site: one list of terms, whose
machine name is unique on that site,
administered under `/admin/structure/categories` by whoever holds `administer
categories`. A site plugin that models groups, clubs or projects can give each
of them **their own vocabularies**, administered by that owner's managers with
the kernel's own term list and term form (B108). A vocabulary with no owner
behaves exactly as before.

A plugin does three things.

### 1. Declare the kind of owner

In the manifest:

```toml
[[vocabulary_owners]]
owner_type = "group"                         # [a-z][a-z0-9_]*, at most 64
label = "Group"                              # what the screens call one owner
path = "/group/{owner}/categories"           # where the kernel serves them
permission = "administer group categories"   # optional, see below
```

`path` is three segments with `{owner}` in the middle. Its first segment may not
be one the kernel serves (`admin`, `api`, `user`, `item`, `static`, …); the
manifest is refused if it is. An owner type or path another enabled plugin
already declared is skipped with a warning (the first plugin by name keeps it).
Declare `permission` with `tap_perm` too if you name one.

The kernel mounts, under `path`:

| Route | |
|---|---|
| `GET /group/{owner}/categories` | the owner's vocabularies |
| `GET …/{vocabulary}` | the term list |
| `GET`, `POST …/{vocabulary}/add` | the add-term form |
| `GET`, `POST …/{vocabulary}/terms/{term}/edit` | the edit-term form |
| `POST …/{vocabulary}/terms/{term}/delete` | delete a term |

Link to them from your own pages; the kernel adds no menu entry.

### 2. Create the owner's vocabularies

With the `vocabulary` host interface (`host_interfaces = ["vocabulary", …]`),
usually when the owner is created:

```rust
use trovato_sdk::host;
use trovato_sdk::types::OwnedVocabularyRequest;

let request = OwnedVocabularyRequest::new("group", &group_id, format!("group_{group_id}_topics"), "Topics")
    .description("What this group writes about")
    .hierarchy(1);
let vocabulary = host::create_owned_vocabulary(&request)?;
let all = host::list_owned_vocabularies("group", &group_id)?;
```

The id is a site-wide machine name (lowercase letters, digits and underscores,
at most 32), so put the owner in it. A plugin may only create and list
vocabularies for owner types it declares (`-90`); a bad id or label is `-91`;
an id in use is `-92`.

### 3. Decide who administers an owner's terms

Implement `tap_vocabulary_owner_access` (list it under `[taps] implements`). The
kernel calls it, on the declaring plugin only, for every request to an owner
route by a signed-in user:

```rust
use trovato_sdk::types::{VocabularyOwnerAccess, VocabularyOwnerAccessRequest};

#[plugin_tap]
pub fn tap_vocabulary_owner_access(request: VocabularyOwnerAccessRequest) -> VocabularyOwnerAccess {
    // `owner_key` is the `{owner}` path segment: a slug, an id, whatever your links use.
    let Some(group) = find_group(&request.owner_key) else {
        return VocabularyOwnerAccess::not_found();
    };
    if is_manager(&group, &request.user_id) {
        VocabularyOwnerAccess::grant(group.id)
    } else {
        VocabularyOwnerAccess::neutral(group.id)
    }
}
```

The kernel decides:

- an anonymous user is sent to sign in, whatever the tap says;
- `not_found()` (no owner id) is a 404;
- `deny` refuses everyone but an administrator;
- `grant` admits;
- `neutral` admits an administrator, or a holder of the declared `permission`, and
  refuses everyone else.

A plugin that does not implement the tap treats the `{owner}` segment as the owner
id, and only the declared permission (or an administrator) admits.

A vocabulary, or a term, that belongs to another owner is a 404 under this
owner's route.

### Limiting a reference field to the item's owner

A term reference field (`FieldType::RecordReference("category_term")`) can be
limited to the vocabularies the item's owner owns, through a field setting:

```rust
let mut field = FieldDefinition::new("field_topics", FieldType::RecordReference("category_term".into()))
    .cardinality(-1)
    .label("Topics");
field.settings = serde_json::json!({
    "vocabulary_owner": { "owner_type": "group", "owner_field": "field_group" }
});
```

The item's owner is the value of `owner_field` on the same item: an id, or a
reference `{"target_id": …}`. Every save, whether from a form, the API or a
plugin, then refuses a term from any other vocabulary, a site-wide one included,
and any term at all on an item with no owner. A form shows the refusal at the
field; the API answers 422. A value the save does not change is not checked
again.

The field's autocomplete offers the same terms the save accepts: only the
vocabularies of the owner named in the form's `owner_field` (or stored on the
item, when the editor may not change that field). An unlimited term field offers
terms from site-wide vocabularies only. Either way, suggestions go only to a user
who may edit the field.

---

### Tags of the site's own vocabularies

The same interface finds and adds tags, in the site's own vocabularies and in
those of the owners the plugin declares. No plugin reads the tag tables.

```rust
use trovato_sdk::types::{AddTagRequest, FindTagsRequest};

// By id, slug or label; a label matches whatever its case.
let tags = host::find_tags(&FindTagsRequest::new("topics").slugs(["rust"]))?;
// As the acting user. The tag there is, or a new one.
let added = host::add_tag(&AddTagRequest::new("topics", "Garbage collection"))?;
let (id, new) = (&added.tag.id, added.created);
```

Finding needs no permission, as a term's page needs none. Adding is decided as
the add-term screen decides it: the user holds `administer categories`, or, for
a vocabulary of the site's own, `create category terms`; else `-93`. The new tag
is audited, clears the caches and runs `tap_categories_term_insert` as one added on
the screen does. The workflow stages are never reached.

## Page builder components

A plugin can add components to the page builder (the `trovato_page_builder`
editor and the `PageBuilder` field type) without touching the kernel. A
component is three files in the plugin directory: a declaration, a Tera
template, and optionally a stylesheet. No WebAssembly is involved; the kernel
reads the files at boot. A component whose content must be up to date on every
view, or that holds a form, is a [live block](#live-blocks): a declaration, and
code in place of the template.

```
plugins/my_site/
├── my_site.info.toml
├── my_site.wasm
├── components/
│   └── promo-cards.component.toml   # the declaration
├── templates/
│   └── pb/
│       └── promo-cards.html         # the template
└── static/
    └── promo-cards.css              # the stylesheet
```

The kernel's own components (Hero, Columns, Card Grid and the rest) are
declared the same way, in
`crates/kernel/src/content/page_builder_components/standard/`. They are the
best set of examples there is.

### How the registry is built

At boot the kernel builds one component registry: the standard set, then every
`components/*.component.toml` of every **enabled** plugin, plugins in name
order and files in name order. Everything reads from it:

- the editor, which builds its component list and every field form from
  `GET /api/v1/page-builder/components`;
- validation, which checks a page builder field on every create and update
  that goes through the item service (the item forms, the JSON API, plugins);
- rendering, which hands each component's template the fields it declares.

A file that does not parse, a field type the kernel does not know, a key a
field type does not take, a missing template or stylesheet, or a type name two
plugins both declare stops the server at boot, with an error naming the file
(and, for a duplicate, both plugins). A plugin may not replace a standard
component either: declare a new type instead.

Like the rest of a plugin, components are restart bound: enabling, disabling or
editing a plugin's components takes effect when the server restarts.

### Why TOML

The declaration is TOML, the format of `.info.toml`, rather than JSON or a
Rust tap: a plugin author already writes it, it allows comments (a component
file explains its choices), the kernel already parses it, and it is read with
unknown keys refused, so a misspelt `max_lenght` is an error at boot instead of
a limit that silently never applies. A declaration rather than a tap also means
the registry needs no plugin code to run before the first request, and the
editor gets the same schema the server validates with.

### The declaration

```toml
# components/promo-cards.component.toml
type = "PromoCards"            # unique across the site; PascalCase
label = "Promo cards"          # what the editor's component list shows
category = "marketing"         # the list's group; new names make new groups
description = "A heading over two to six cards."
template = "pb/promo-cards.html"     # optional; default pb/<kebab-case type>.html
stylesheets = ["promo-cards.css"]    # optional; paths under the plugin's static/
classes = ["promo-cards--two", "promo-cards--three"]  # every class a select may add
# scripts = ["promo-cards.js"]  # optional: ES modules under the plugin's static/
# live = true                  # optional: drawn by tap_component, not a template (see Live blocks)
# zones = ["main"]             # optional: named areas other components drop into
# in_editor = false            # optional: validate and render it, but do not offer it
# page_heading = true          # optional: may be the page's one level 1 heading (the standard Hero is)

[[fields]]
name = "heading"
type = "text"
label = "Heading"
max_length = 80
default = "Why teams choose us"
```

Every field takes `name` (letters, digits and underscores, starting with a
letter; `id` is reserved), `type`, and optionally `label`, `help` (a line under
the field in the editor), `required`, `default` (what a newly dropped component
starts with; it is not applied at render time), `hidden` (kept and validated,
not shown in the editor) and `deprecated` (a sentence saying what replaced it;
implies the field is on its way out).

A `url` or `image` field may also set `decorative = true`: what it shows is
decoration (the standard Quote's avatar sits beside the speaker's name), so it
needs no alt text and the template should draw it with `alt=""`. An `image`
field declared decorative is never refused for missing alt text, in a list
entry as at the top level. A `url` prop the template draws as an image and
that is not declared decorative still needs an `imageAlt`, `image_alt` or
`alt` prop beside it, or `isDecorative`, as before.

### Field types

Every rule below is checked on the server when the page is saved. A page that
breaks one is refused with an error naming the component and the field, for
example `field_layout.content[2].cards[1].title: is required`; the item form
shows it above the editor, and the JSON API returns it in a 422.

| Type | Stored as | Keys | Checked on save | The template receives |
|------|-----------|------|-----------------|-----------------------|
| `text` | string | `max_length`, `min_length`, `multiline` (a textarea in the editor) | length in characters | the string, autoescaped by Tera |
| `rich_text` | Markdown string | `max_length`, `min_heading` (default 2) | length of the Markdown | the string, and `<name>_html`: the kernel's sanitized rendering, headings shifted to start at `min_heading` |
| `number` | number | `min`, `max`, `integer` | range, whole number | the number |
| `heading_level` | 2 to 6 (1 too, on a `page_heading` component) | none | 2 to 6; level 1 only on a component that declares `page_heading = true`, and only one such heading per page | the number |
| `url` | string | none | relative, or `http`, `https`, `mailto`, `tel`; no whitespace | the URL, or nothing if unsafe |
| `image` | `{ src, alt, decorative }` | `alt_max_length` (default 250) | `src` is a safe URL; `alt` is required unless `decorative` is true (WCAG 1.1.1) | `{ src, alt, decorative }`, with `alt` empty when decorative |
| `link` | `{ url, label, new_tab }` | `label_max_length` (default 120) | `url` is safe; a link has a label a screen reader can announce | `{ url, label, new_tab }` |
| `select` | string | `options = [{ value, label, class }]` | the value is one of the options | the value; its `class`, if any, goes into `variant_classes` |
| `boolean` | `true` / `false` | none | is a boolean | the boolean |
| `list` | array of objects | `fields` (the entry's own fields, any type but `list`), `min_items`, `max_items`, `default_item` | count, and every entry's fields by their own rules | an array of entries, each normalized the same way |
| `reference` | string id; a gather reference may be `{ "id": …, "args": { … } }` | `target = "item"` or `"gather"`; `item_type` (item); `lens` (item, default `summary`); `limit` (gather, default 10, at most 50) | an item UUID, or a gather query id; each argument one the gather declares, a fixed string or `{ "from": "item.<field>" }` naming a field of the page's type; at most 200 item references and 20 gather references a page | item: `{ id, title, type, url, rendered }`; gather: `{ id, label, url, total, rows, html }`; and `<name>_unavailable` when the reference names something that is gone or not for this viewer |
| `lens` | string | none | a lens name | the lens name: the lens this component's item references are drawn through |

A reference is resolved when the page is viewed, as the viewer: an item the
viewer may not see, an item of another type than `item_type`, a gather the
viewer may not run, or one that no longer exists is simply absent, and the
template renders without it.

**Items through a lens.** An item reference's `rendered` is the item drawn
through a lens by the display plan, as a listing draws its rows, with the
item's field access applied exactly as on its own page: a field the viewer
may not see is not in it. The lens is the component's own `lens` field when
it has one and the page sets it (so the editor picks), else the reference
field's `lens`, else `summary`. Every item reference of a page is loaded in
one statement, checked for the viewer in one batch, its address read in one
query and drawn in one batch whatever lenses they use, so the page's statements
do not grow with its references. The page links the stylesheets and modules
the lenses need. `rendered` is markup the plan produced and the
component is sanitised again after it is drawn: print it with
`{{ ref.rendered | safe }}` and a `{# SAFE: … #}` comment. A template that
reads only `id`, `title`, `type` and `url` renders as before.

**Gather arguments.** A gather reference may give its gather arguments: the
names its filters and its relationships' conditions read as a URL argument
(`{ "url_arg": "topic" }`). A fixed
value reaches the gather as `?topic=…` would; `{ "from": "item.field_topic" }`
reads the page item's own field, after its field access filter. A `from`
field that is empty on the page, or that the viewer may not see, makes the
listing show its empty text, never every row. An argument the gather does
not declare, or a `from` field the page's type lacks, is refused on save, at
the component and field holding it; a gather the writer may not run is
checked as one that does not exist. The
editor offers one input per argument the gather declares, each "a fixed
value" or "from this page's field".

**Limits.** A page resolves at most 200 item references and 20 gather
references; a save past either is refused with the limit named. A page
stored before the limits that holds more listings draws its first 20; a
viewer who may compose layouts sees each component drawn, with a note naming
the limit before it for each reference it holds past the limit. References in
zones count in the order the zones are drawn.

#### Markdown

A `rich_text` field's `<name>_html` and the `markdown` Tera filter
(`{{ body | markdown | safe }}`, `markdown(min_heading=2)` to shift headings)
are one renderer, `trovato_kernel::theme::render_markdown`. It reads CommonMark
plus four GitHub extensions, and nothing else (no smart punctuation, heading
attributes, definition lists or math):

| Extension | Source | Renders as |
|-----------|--------|------------|
| Tables | a pipe table with a delimiter row, `:--`, `:-:` and `--:` for alignment | `<table>` with `<thead>` and `<tbody>`; an aligned column's `th` and `td` carry `class="align-left"`, `"align-center"` or `"align-right"`, never an inline `style` |
| Footnotes | `text[^note]` and a `[^note]: definition` block | `<sup class="footnote-reference"><a href="#fn-1" id="fnref-1">1</a></sup>`, and the definition as `<div class="footnote-definition" id="fn-1">`, numbered in order of first appearance |
| Strikethrough | `~~text~~` | `<del>text</del>`; a single tilde stays a tilde, so `~1,200` is not struck out |
| Task lists | `- [ ]` and `- [x]` list items | `<input type="checkbox" disabled="">` (`<input type="checkbox" checked="" disabled="">` when ticked) at the start of the `li` |

The output is sanitized after rendering. Raw HTML in the source is cleaned to
the same allowlist, which admits exactly what the table above lists: the
alignment and footnote classes on their own elements, ids of the form `fn-<n>`
on a `div` and `fnref-<n>` on an `a`, and an `input` the sanitizer always
makes `disabled`, whose `type` survives only as `checkbox` and whose only other
attribute may be `checked`. A theme
styles alignment with the classes, for example
`td.align-right { text-align: right; }`; the kernel ships no table CSS.

### Templates

A component's template is found on the kernel's template search path, the
same one every page template uses. An enabled plugin's `templates/` directory
is on it at the lowest precedence, below the kernel's `templates/` and any
`TEMPLATES_DIR`, so a theme can restyle a plugin's component by shipping a
template of the same name, and a plugin cannot replace a kernel template. Name
yours after the component (`pb/promo-cards.html`), not after something generic.

The template's context holds:

- the component's **declared fields only**, each normalized to its type: a
  select value outside its options, an unsafe URL or a value of the wrong type
  is left out, so the template's `default(...)` applies. Keys the page carries
  that the declaration does not name never reach the template.
- `variant_classes`: the classes the chosen select options add, space
  separated. The kernel takes them from the option's `class`, and an option's
  `class` must be listed in the component's `classes`, or the server will not
  start.
- `zones`, for a component that declares any: each zone's children, already
  rendered.

Everything a template outputs goes through the page builder's HTML sanitizer.
It has **no `style` attribute**: a component expresses a colour, a spacing or a
layout as a declared class, never as inline CSS from a prop. `class`,
`aria-label`, `role` and `lang` survive on any element, the ARIA state attributes (`aria-expanded`, `aria-controls`, `aria-labelledby`,
`aria-describedby` and the rest of the display layer's list), and every `id`, along with ammonia's
default structural tags and attributes (`href`, `src`, `alt` and the like) and
`section`, `article`, `aside`, `nav`, `figure`, `details` and `summary`;
scripts, event handlers and `javascript:` URLs do not. `target="_blank"` is
the one `target` kept, and such a link gets `rel="noopener noreferrer"`.

#### Ids and anchors

Every `id` a template writes is kept with the prefix `pb-` added (`id="intro"`
leaves as `id="pb-intro"`, and a value that already starts with `pb-` is left
as it is), and so a component cannot avoid it. The values of `aria-controls`,
`aria-labelledby` and `aria-describedby`, and an in page `href="#intro"`, get
the same prefix in the same output, so a reference still points at its target:
write the id you mean, and let the kernel prefix both ends. Two components on
one page keep distinct ids by their own naming. The template's context holds
`component_uid`, a number that is different for every component drawn on the
page, for a template to put in the ids it builds (the Accordion's are
`accordion-<component_uid>-item-<n>`); a template that writes a fixed id
should expect it to clash when the component is used twice.

To link to an anchor from outside the page, use the prefixed id:
`/about#pb-pricing` for `id="pricing"`. A link that was written before the
prefix existed, `/about#pricing`, no longer lands on the anchor.

#### The page heading

The item page prints the item's title as the page's one `<h1>`. A page whose
Hero is the real heading says so: a component declared `page_heading = true`
(the standard Hero) may be set to `headingLevel` 1, and then the item page
leaves out its own title heading, so the page has exactly one. At most one
component per page may be level 1; saving a second is refused with a field
error on its `headingLevel`, and a stored page that holds two draws only the
first. Every other component keeps 2 to 6.

```html+jinja
{#- templates/pb/promo-cards.html -#}
{% set hlevel = headingLevel | default(value=2) %}
<section class="promo-cards {{ variant_classes }}">
  {% if heading %}<h{{ hlevel }} class="promo-cards__heading">{{ heading }}</h{{ hlevel }}>{% endif %}
  {% for card in cards | default(value=[]) %}
  <article class="promo-cards__card">
    <h{{ hlevel + 1 }}>{{ card.title | default(value="") }}</h{{ hlevel + 1 }}>
    {# SAFE: text_html is the kernel's sanitized Markdown rendering of a rich_text field. #}
    {% if card.text_html %}{{ card.text_html | safe }}{% endif %}
    {% if card.link %}<a href="{{ card.link.url }}">{{ card.link.label }}</a>{% endif %}
  </article>
  {% endfor %}
</section>
```

The kernel's accessibility checks apply to plugin components too: an `image`
field without alt text that is not marked decorative is refused on save, and
a stored one is not drawn rather than drawn as an unlabelled image. A page
whose headings skip a level is logged as a warning.

A component that cannot be drawn, because its template fails (a variable it
does not guard with `default`, a filter given the wrong type), its template is
missing, or it fails the accessibility checks, hides only itself: the rest of
the page renders. A visitor sees nothing in its place; someone with `use page
builder` sees `<div class="pb-render-error" role="note">` saying the
component, by its `label`, could not be shown, in the canvas and on the page
(`templates/pb/render-error.html`); a component with zones shows none of its
children then, on either. The failure is logged with the component type and
the item.

### Stylesheets

`stylesheets` lists CSS files under the plugin's `static/` directory. The
kernel serves an enabled plugin's `static/` at `/static/plugins/<plugin>/`,
and a page links each stylesheet in its `<head>` once, and only if a component
that declares it is on the page. The standard components' styles,
`/static/css/page-builder.css`, are linked the same way. The editor's canvas
is a frame that links the site's own sheets (those the stock `base.html`
links for the item's page) and the stylesheets of the components on the
canvas, in page order, so the canvas matches the page.

Write the CSS against your own classes, and set colours on the component's
own elements: the theme colours headings and paragraphs, and a heading on a
dark background will take the theme's dark colour unless your rule is at least
as specific (`.promo-cards .promo-cards__title`).

### Live blocks

A live block is a component your plugin's code draws each time a page is
viewed: seats left, tonight's price, a booking form. An editor places it, moves
it and fills in its fields like any other component. Its file says
`live = true` and names no template:

```toml
# components/seats-left.component.toml
type = "SeatsLeft"
label = "Seats left"
category = "events"
description = "How many seats an event has left, and a form to take one."
live = true
stylesheets = ["seats.css"]      # optional, as on any component
scripts = ["seats.js"]           # optional: ES modules under static/

[[fields]]
name = "event"
type = "text"
label = "Event code"
required = true
max_length = 40
```

`type`, `label`, `category`, `stylesheets`, `classes`, `in_editor` and every
field type work as they do on a component with a template. `template`, `zones`
and `page_heading` do not go with `live = true`, and a plugin with a live
component must implement `tap_component`. Breaking either rule stops the server
at boot with an error naming the file.

The plugin then draws it. This is the whole plugin but for its table
(`seats_event`, with `code` and `seats`):

```rust
use serde_json::json;
use trovato_sdk::escape_html;
use trovato_sdk::host::db;
use trovato_sdk::prelude::*;

fn seats_left(event: &str) -> i64 {
    db::select(&json!({
        "table": "seats_event", "columns": ["seats"], "where": {"code": event}, "limit": 1
    }))
    .ok()
    .and_then(|rows| rows.first().and_then(|row| row["seats"].as_i64()))
    .unwrap_or(0)
}

#[plugin_tap]
pub fn tap_component(request: LiveBlockRequest) -> LiveBlockAnswer {
    let mut answer = LiveBlockAnswer::new();
    for block in &request.blocks {
        if block.component != "SeatsLeft" {
            continue;
        }
        let event = block.text("event");
        let body = format!("<p>{}: {} seats left</p>", escape_html(event), seats_left(event));
        let form = json!({
            "form_id": "seats_take",
            "action": "/seats/take",
            "elements": {
                "name": {"type": "textfield", "title": "Your name", "required": true, "weight": 0},
                "event": {"type": "hidden", "default_value": event},
                "back": {"type": "hidden", "default_value": request.path},
                "take": {"type": "submit", "value": "Take a seat", "weight": 10}
            }
        });
        answer.draw(&block.key, LiveBlockOutput::html(body).with_form(form));
    }
    answer
}

#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![MenuRoute::route("POST", "/seats/take", "take").title("Take a seat")]
}

#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    let event = request.form_value("event").unwrap_or_default();
    let left = seats_left(event);
    // Two visitors may send at once: take the seat only if the number is still
    // the one just read.
    let taken = left > 0
        && db::update(
            "seats_event",
            &json!({"seats": left - 1}),
            &json!({"code": event, "seats": left}),
        ) == Ok(1);
    let said = if taken {
        StatusMessage::status("The seat is yours.")
    } else {
        StatusMessage::error("That seat is gone. Try again.")
    };
    ApiResponse::redirect(request.form_value("back").unwrap_or("/")).with_message(said)
}
```

```toml
# seats.info.toml, the parts that matter here
[taps]
implements = ["tap_component", "tap_menu", "tap_page"]

[capabilities]
host_interfaces = ["logging", "db"]
db_tables = ["seats_event"]
```

**The call.** The kernel calls each plugin once per page, with all the live
blocks of that plugin on it, so read shared data once and answer every block. A
page with no live block calls nothing. The call runs as the viewer, under the
limits and with the host interfaces of a `tap_page` call.

| `LiveBlockRequest` | |
|---|---|
| `path` | the page's address as asked for, language prefix included, query string not |
| `language` | the language the page is drawn in |
| `item_id` | the item the page shows, which the viewer may see; on an account's page, the item its profile is; absent in the editor and for an unsaved item |
| `user_id`, `authenticated` | the viewer, as `tap_page` receives them |
| `blocks` | for each block its `key`, its `component`, its `fields` by name and its `variant_classes` |

`fields` holds what a template would get: declared fields only, each checked
and of its type, a field left alone absent, and `<name>_html` beside a
`rich_text` field. Text in it is what an editor typed, so pass it through
`escape_html`. The form values a visitor sends are that visitor's to change,
hidden ones too, so check in `tap_page` whatever matters.

**The body** is cleaned as `tap_item_view` output is: a script that runs, an
event handler, a `style` attribute or a hand written `<form>` does not reach the
page, and there is no switch for raw HTML. Structured data in a valid
`<script type="application/ld+json">` is kept, as it is there. An `<h1>` becomes an `<h2>`, because
the page has its heading already. The kernel puts the block in an element with
the component's classes. An `id` you write is kept, so build it from
`block.key` when a page may hold the block twice. An empty body with no form
takes no place on the page.

**The form** has the shape `ApiResponse::form` takes, and the same rules: its
`form_id` starts with your plugin's name and an underscore, and the kernel adds
the token, checks required fields and calls the form taps ([Forms](#forms)).
Two things differ. `action` is required and names one of your own `tap_page`
`POST` routes; a form without one, or naming any other address, is refused and
logged, and its block is hidden. And an AJAX callback, a scripted widget, an
`on` attribute or markup the cleaner refuses does not work in one. Your route gets
a good submission in `form_values`. One that fails comes back in its block, on
the page it was sent from, under status 422, with the errors and what the
visitor typed, and the rest of the page as it is now. A form works only on the site,
and for the browser session, it was drawn for.

**Never stale.** A page holding a live block is stored neither by the page
cache nor by a CDN: it is sent as `private, no-store` to everyone. Put a live
block on the pages that need one, not in every page's layout.

**When it fails.** A plugin that traps, runs out of time or answers something
unreadable loses all of its blocks on that page, since they share the call; a
block with no entry in the answer, an unreadable entry or a refused form loses only
itself. The page is served with everything else on it. A visitor sees nothing
there, a person with `use page builder` sees the note a broken component gets,
and the log says which plugin and component.

**Limits.** A page holds at most 20 live blocks, all its page builder fields
together; a save past that is refused. Each form drawn takes one of the 32
tokens a visitor's session keeps, so a page of many forms opened again in
another tab can leave the first tab's forms refused, to be sent from a fresh page.

**In the editor.** The canvas shows what your code answers, called as the
editor, once for each batch of changed blocks. A form is drawn with its
controls switched off, and nothing is stored for it. A component's `scripts` do
not run on the canvas.

**On a hosted network** a block is drawn only on a site that runs its plugin.
Elsewhere the component is not offered, a page holding it shows nothing in its
place, and your code is not called.

`plugins/test_page_builder_components` declares a counter (`LiveCounter`) and a
signup form (`LiveSignup`) this way, and
`crates/kernel/tests/page_builder_live_blocks_test.rs` tests them.
`plugins/trovato_display_example` has a smaller one that lists recent people.

### Scripts

`scripts` lists ES modules under the plugin's `static/` directory, on a live
component or one with a template. They are checked at boot as `stylesheets` are,
and a page links each once, and only if a component that declares it is on the
page. The site's content security policy does not change, so a module is a file
and never inline code. Find your elements by class rather than by `id`: the
component may be on the page twice. The editor's canvas does not run them.

### In the editor

The editor needs no change for a new component, and a component needs no
React code. Each field type has its editor control (a textarea for
`rich_text` with a server-rendered preview, a media library picker with an alt
text box and a decorative checkbox for `image`, a search box for `reference`,
a sortable list for `list`). The canvas draws every component, the standard
set's and yours alike, by asking the kernel to render it
(`POST /api/v1/page-builder/preview`, batched) with the same template,
sanitizer and checks as the page, in a frame styled by the site's own
stylesheets, so what the editor shows is what the page will show. A component
with zones gets the editor's drop zones where its template draws each zone's
children. See [page-builder.md](page-builder.md#the-canvas).

### A complete example

`plugins/test_page_builder_components` is a working plugin with two
components: `PromoCards` (a heading over a list of cards, each with an
eyebrow, a title, rich text and a link, and a select of how many cards to a
row) and `FeatureBanner` (a select of tone and image position, an image, a
title, rich text and a call to action). Its integration test,
`crates/kernel/tests/page_builder_components_test.rs`, shows the registry
listing them, a valid page saving and rendering, and an invalid one refused
with an error at each field. The same plugin declares the two root fields
above in `components/page.root.toml` and ships the footer call to action tile
template, and the same test file renders a page in each footer mode.

### Page root fields

A page builder page has one built in page level field, its `title`. A plugin
can declare more, for settings that belong to the page rather than to any one
component: whether the site's footer call to action shows on this page, a
page's accent, a campaign code. They are declared in the same field format as
component fields, edited in the editor's page settings form, checked on every
save by the same rules, and handed to page, region and tile templates.

#### The file

Root fields live in `components/<name>.root.toml`, beside the components. A
plugin may ship more than one such file; they are read in file name order
after its components. The file holds only what a root field needs: a list of
`[[fields]]` and, optionally, `classes`.

```toml
# components/page.root.toml
classes = ["page--quiet"]        # optional: every class a root select may add

[[fields]]
name = "footer_cta_mode"
type = "select"
label = "Footer call to action"
help = "Keep the site's call to action, hide it on this page, or replace it."
default = "default"
options = [
  { value = "default", label = "Site default" },
  { value = "hide", label = "Hide", class = "page--quiet" },
  { value = "custom", label = "Custom" },
]

[[fields]]
name = "footer_cta_content"
type = "rich_text"
label = "Custom call to action"
max_length = 280
```

It is a file of its own, not a `[page_root]` table in a component file,
because a root field belongs to no component: it has no type name, template,
category or stylesheet, a component file must have most of those, and a page
needs its root fields whether or not that component is on it. The file is the
component format with everything but the fields taken away, so the parser,
the field types and their keys, limits and checks are the ones above, and it
is read with unknown keys refused in the same way.

Every field type is allowed, with the same keys. Three names are reserved:
`title` (built in), `props` (where current Puck versions nest root values) and
`variant_classes` (see below). A root field name is unique across the site:
two enabled plugins declaring the same one stop the server at boot, with an
error naming both plugins and both files, as a duplicate component type does.
A `default` the field's own rules refuse (a select default that is not one of
its options) is an error at boot too.

#### Defaults

Unlike a component field's, a root field's `default` is applied when the page
renders: a page with no value for the field (absent, `null` or empty text),
and every page with no page builder content at all, gets the declared default.
A theme or tile template can therefore rely on `page_root.footer_cta_mode`
always having a value when the field declares a default. The editor also
starts a new page's settings at the defaults.

#### Validation

On every create and update through the item service, a page builder field's
root is checked like a component's props: each declared root field by its
type and limits, `title` as text. An error is reported at
`<item field>.root.<field>`, for example
`field_layout.root.footer_cta_mode: 'blink' is not one of: default, hide, custom`,
on the item form and as a 422 from the JSON API.

A root key that no enabled plugin declares is refused on save, so a misspelt
name, or a value meant for a plugin that is now disabled, is not stored
silently. A stored page is never validated to render: such a key is simply
not passed to templates, and the page renders as before. The editor drops
undeclared root keys when it writes the page, since it offers no form in which
one could be removed.

Puck keeps the root's values under `root.props` in current versions and
directly under `root` in older ones. The editor stores them flat,
`{ "root": { "title": "…", "footer_cta_mode": "hide" } }`; the kernel reads
either shape, and a key in both takes the value under `props`.

#### Templates: `page_root`

Every page template (`page.html` and its suggestions), the item template, and
every tile template rendered on the same request receive `page_root`:

- `page_root.title`, the root title, when it is text;
- one key per declared root field: the page's value or the declared default,
  normalized as a component prop is (a value outside a select's options, an
  unsafe URL or a value of the wrong type is left out), and for a `rich_text`
  field `<name>_html`, the kernel's sanitized rendering;
- `page_root.variant_classes`, the classes the chosen select options add,
  each one listed in a root file's `classes`. As for components, a root value
  never becomes inline CSS: a variant is a declared class.

A page with no page builder field, or a request that is not an item at all,
gets the defaults. Region templates are tiles: a `menu` or `gather_query`
tile's template gets `page_root` beside its own variables, and a
`custom_html` tile is rendered through `elements/tile--custom_html--<machine
name>` or `elements/tile--custom_html` when either template exists, with
`tile`, `body` (its filtered HTML) and `page_root`. A tile whose template
renders nothing but whitespace is left off the page, wrapper and all.

A sitewide footer call to action that a page can keep, hide or replace, as a
custom HTML tile named `pb_footer_cta` in the `footer` region and this
template in the plugin's `templates/elements/tile--custom_html--pb_footer_cta.html`:

```html+jinja
{%- set mode = "default" -%}
{%- if page_root.footer_cta_mode is defined %}{% set mode = page_root.footer_cta_mode %}{% endif -%}
{%- if mode == "hide" -%}
{%- elif mode == "custom" and page_root.footer_cta_content_html is defined -%}
{# SAFE: footer_cta_content_html is the kernel's sanitized Markdown rendering of a rich_text root field. #}
<div class="footer-cta footer-cta--custom">{{ page_root.footer_cta_content_html | safe }}</div>
{%- else -%}
{# SAFE: body is the tile's body, already through its text format's filter pipeline. #}
<div class="footer-cta footer-cta--default">{{ body | safe }}</div>
{%- endif -%}
```

#### In the editor

`GET /api/v1/page-builder/components` serves the root fields beside the
components, as `root_fields`: each in the component field format plus its
`source`. The editor builds its page settings form (Puck's root fields, shown
under "Page" when no component is selected) from them: the title first, then
each declared root field in load order, with the same control per type as a
component field.

---

## Testing

### Unit Testing

Create tests in your plugin's `src/lib.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_content_type_definition() {
        let types = tap_item_info();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].machine_name, "my_type");
    }
}
```

Run with:

```bash
cargo test -p my_plugin
```

### Integration Testing

For full integration tests, use the kernel's integration-test helper
`TestApp`, in `crates/kernel-test-common/src/lib.rs` (a test file reaches it as `mod common;`). It is not part of the kernel
library, so the test file lives in `crates/kernel/tests/`:

```rust
// In crates/kernel/tests/my_plugin_test.rs
mod common;
use common::TestApp;

#[tokio::test]
async fn test_plugin_route() {
    let app = TestApp::new().await;

    let response = app.request(
        Request::get("/my-plugin-route").body(Body::empty()).unwrap()
    ).await;

    assert_eq!(response.status(), StatusCode::OK);
}
```

---

## Deployment

### Building for Production

```bash
# Build optimized WASM (the plugin must be listed in the workspace `members`)
cargo build -p my_plugin --target wasm32-wasip1 --release

# Copy to plugins directory
cp target/wasm32-wasip1/release/my_plugin.wasm plugins/my_plugin/
```

### Plugin Loading

The kernel automatically loads plugins on startup:

1. Reads all `*.info.toml` files in `/plugins/`
2. Validates tap declarations against known taps
3. Resolves dependencies (topological sort)
4. Compiles WASM modules
5. Registers taps in the tap registry

### Enabling/Disabling

Plugins can be enabled or disabled at `/admin/plugins` or with `trovato plugin enable <name>` and `trovato plugin disable <name>`. Disabled plugins are not loaded. A disabled plugin is uninstalled with the Uninstall button at `/admin/plugins` or `trovato plugin uninstall <name>`, which drops the tables its migrations created and takes its permissions from every role; it is refused while the plugin is enabled. Each of these calls the plugin's lifecycle tap ([Plugin Lifecycle](#plugin-lifecycle)).

---

## Best Practices

### Do

- **Use the SDK prelude**: `use trovato_sdk::prelude::*;`, plus `use trovato_sdk::host;` for host calls (the prelude does not include `host`)
- **Return meaningful errors**: `Err("Specific error message".into())`
- **Use structured queries**: Prevents SQL injection
- **Check permissions**: Before sensitive operations
- **Handle missing data gracefully**: Use `Option` and provide defaults

### Don't

- **Don't panic**: Panics abort the tap; return errors instead
- **Don't use global mutable state**: Each request gets a fresh instance
- **Don't make direct HTTP calls**: Use host functions (when available)
- **Don't access the filesystem**: Plugins run in a sandbox
- **Don't assume execution order**: Use tap weights for ordering
- **Don't store secrets in code**: Use persistent variables

### Performance Tips

1. **Minimize cross-boundary calls**: Batch data access when possible
2. **Keep payloads small**: Large JSON payloads add serialization overhead
3. **Avoid deep nesting**: In RenderElement trees
4. **Use weight ordering**: Instead of nested conditionals

### Security

1. **Always validate input**: Don't trust data from users
2. **Use structured queries**: Never concatenate SQL
3. **Check permissions**: Before modifying data
4. **Sanitize output**: Use `filtered_markup` for user content
5. **Don't expose sensitive data**: In error messages

---

## Money

Use `trovato_sdk::money` for amounts, checked arithmetic, percentage shares, allocation and locale aware input and display. Store `amount_minor` in a `BIGINT` and the ISO 4217 currency code in a `CHAR(3)`. When applying a rate, store its basis points and the named rounding rule on the line. See the [money crate example](../crates/money/README.md).

---

## Appendix: Complete Example

<!-- guard: the blog content type example -->

Here's a complete blog plugin example. It is a teaching example: the shipped
`plugins/trovato_blog` is smaller (no `tap_item_view`, its listing a gather at
`/blog`), so read its source for what the kernel ships.

```rust
//! Blog plugin for Trovato CMS

use trovato_sdk::prelude::*;

// === Content Type Definition ===

#[plugin_tap]
fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![
        ContentTypeDefinition {
            machine_name: "blog".to_string(),
            label: "Blog Post".to_string(),
            description: "Blog posts with body and tags".to_string(),
            title_label: None,
            fields: vec![
                FieldDefinition::new("body", FieldType::TextLong)
                    .label("Body")
                    .required(),
                FieldDefinition::new("tags", FieldType::RecordReference("category_term".into()))
                    .label("Tags")
                    .cardinality(-1),
            ],
        }
    ]
}

// === Item View ===

#[plugin_tap]
fn tap_item_view(item: Item) -> RenderElement {
    // Only handle blog items
    if item.item_type != "blog" {
        return render::container().build();
    }

    let body = item.get_text_value("body");

    render::container()
        .class("blog-post")
        .child("title",
            render::markup("h1", &item.title)
                .class("blog-title")
                .weight(-10)
                .build()
        )
        .child("meta",
            render::markup("div", &format!("Posted: {}", format_date(item.created)))
                .class("blog-meta")
                .weight(-5)
                .build()
        )
        .child("body",
            render::filtered_markup(
                &body.as_ref().map(|b| b.value.as_str()).unwrap_or(""),
                body.as_ref().map(|b| b.format.as_str()).unwrap_or("plain_text")
            )
            .class("blog-body")
            .build()
        )
        .build()
}

// === Access Control ===
// Most plugins don't need tap_item_access — the kernel handles published-item
// access and falls back to "{operation} {type} content" permission checks.
// Only implement this if you need custom logic (e.g., private items visible
// only to their author).

#[plugin_tap]
fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    if input.item_type != "blog" {
        return AccessResult::Neutral;
    }

    // A signed in author can always access their own posts, drafts included
    if input.user_authenticated && input.user_id == input.author_id {
        return AccessResult::GrantUnpublished;
    }

    // Defer to kernel permission fallback
    AccessResult::Neutral
}

// === Routes ===

#[plugin_tap]
fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/blog", "Blog")
            .callback("blog_listing")
            .permission("access content"),
        MenuDefinition::new("/blog/{id}", "View Post")
            .callback("blog_view")
            .permission("access content"),
    ]
}

// === Permissions ===
// Use crud_for_type() for standard view/create/edit/delete permissions matching
// the kernel fallback format. Author access ("own" semantics) is handled by
// tap_item_access above, not by permission strings.

#[plugin_tap]
fn tap_perm() -> Vec<PermissionDefinition> {
    PermissionDefinition::crud_for_type("blog")
}

// === Helpers ===

fn format_date(timestamp: i64) -> String {
    // Simple date formatting
    let secs = timestamp;
    format!("{}", secs) // Replace with proper formatting
}
```

With `blog.info.toml`:

```toml
name = "blog"
description = "Provides a blog content type with tags"
version = "1.0.0"
dependencies = []

[taps]
implements = [
    "tap_item_info",
    "tap_item_view",
    "tap_item_access",
    "tap_menu",
    "tap_perm",
]
weight = 0

# The code above calls no host function. Add the interfaces you use here
# before calling one (see plugin-capabilities.md).
[capabilities]
host_interfaces = []
```

<!-- /guard -->


### Handling disabled AI

An AI request refused by the site returns `ERR_AI_DISABLED` (`ai_disabled`, value `-29`) on the normal negative integer error path. Skip the work and log once per job. A field rule can leave the field alone and let the item save finish. Generic plugin HTTP returns the same code for a configured AI provider host under a global restriction.
