# Plugin capabilities

What each key under `[capabilities]` in a plugin's `{name}.info.toml` grants,
and what it costs to grant it. This is the page to read before installing a
plugin: the manifest is the whole of what a plugin may do, and the kernel
enforces it.

A manifest with no `[capabilities]` table gets nothing: no host interface, no
tables, no `raw_sql`. A plugin that declares the table gets exactly what it
names. The struct is `PluginCapabilities` (`crates/kernel/src/plugin/info_parser.rs`).

```toml
[capabilities]
host_interfaces = ["logging", "query", "item-api"]
db_tables       = []         # tables beyond the ones the plugin's migrations create
site_tables     = []         # own tables whose rows each belong to one site
raw_sql         = false
item_background = false
```

## The keys

| Key | Default | Grants |
|---|---|---|
| `host_interfaces` | `[]` | The host interfaces the plugin's linker exposes. A call to one it did not declare cannot link. The names are in [the list below](#host-interfaces). |
| `db_tables` | `[]` | Tables the `db` calls and `query` may reach beyond the ones the plugin's own migrations create. The kernel's own tables are closed to plugins: a manifest that names one is refused and the plugin does not load. See [Kernel tables](#kernel-tables). |
| `site_tables` | `[]` | The plugin's own tables whose rows each belong to one site. See [`site_tables`](#site_tables). Added in 0.107.0 (BG54a). |
| `raw_sql` | `false` | `db.query-raw` and `db.execute-raw`. See [`raw_sql`](#raw_sql). |
| `item_background` | `false` | `item-api` and content reads through `query` from cron and the queue worker, where there is no user, with kernel authority. Without it those calls are refused (-61). |
| `ai_background` | `false` | `ai-request` from cron and the queue worker, charged to the plugin's own budget. |
| `user_directory` | `false` | `user-api.load-users`, `find-user-by-name` and `find-users-by-name-prefix`: public facts about other members, by id, exact name or name prefix. Never an address. |
| `mail_users` | `false` | `mail.send-to-user`: mail a member by id, the kernel resolving the address. |
| `mail_addresses` | `false` | `mail.send-to-address`: mail one address the plugin supplies, such as a booking guest's. Needs the operator to name the plugin in `PLUGIN_MAIL_ADDRESS_ALLOW` too; without both the call is refused (-59). |
| `http_max_transfer` | 1 MB | The byte ceiling of one streaming HTTP fetch, clamped to 16 MB. |
| `public_functions` | `[]` | Functions other plugins may call through `plugin-api.invoke`. |

## Host interfaces

`item-api`, `db`, `variables`, `request-context`, `user-api`, `cache-api`,
`plugin-api`, `logging`, `ai-api`, `crypto-api`, `http`, `queue`, `mail`,
`text-format`, `query`, `vocabulary`, `timer`, `group-api`, `geo`, `doc-convert`, `message`. What each holds is in `crates/wit/kernel.wit` and
[plugin-development.md](plugin-development.md#host-functions).

Two of them are how a plugin does ordinary website work without `raw_sql`:

- **`query`** runs a Gather definition. Over content it reads for the request's
  viewer, on the request's stages, in its language, and returns each row's URL;
  the plugin cannot switch any of that off. Over the plugin's own tables it
  reads them as they are, with grouping and aggregates.
- **`item-api`** reads and writes items and their translations through the
  kernel's item service, which decides access, fires the item taps and keeps
  the item cache right.

- **`doc-convert`** (B297c) converts a stored file (DOCX, ODT, PDF or plain
  text) to Markdown: `convert-file(file-id, options-json)` returns
  `{markdown, images, report}`, saving the document's images as permanent files
  of the source file's owner. In a request the acting user must be able to view
  the file. From cron or the queue worker the plugin must also declare
  `item_background`, else the call is `denied`. The `trovato_doc_ingest` plugin ([guide](doc-ingest.md)) uses it. A PDF with no text layer is
  `needs-ocr`, its own answer. Errors are `-120` to `-126`
  ([plugin-error-codes.md](plugin-error-codes.md)). The service and its
  limits are in [document-conversion.md](design/document-conversion.md).

`db` covers the plugin's own tables: `select`, `insert`, `update` and `delete`
with conditions, `upsert`, `insert-many` up to 500 rows, and `batch`, up to 50 writes in one transaction.

`timer` sets, reads and cancels the plugin's own precise timers, and the
kernel calls `tap_timer` when one is due. Its table, `scheduled_timer`, is on
the protected floor: no `raw_sql` plugin reads or writes another owner's
timers. See [plugin-timers.md](plugin-timers.md).

## Kernel tables

A plugin reaches its own tables and none of the kernel's. Every table and view
the kernel's migrations make, and every name PostgreSQL or the migration ledger
keeps for itself (`pg_...`, `information_schema`, `_sqlx...`), is refused in the
structured `db` calls and in raw SQL with `ERR_TABLE_NOT_DECLARED` (-16). The
host log names the plugin, the table and what to use instead. Reading a kernel
table is refused as writing one is.

| For | Use |
|---|---|
| Content: items, their fields, translations and addresses | `query` to list, `item-api` to load and save |
| Accounts | `user-api` |
| Settings | `variables`, and `[config.settings]` in the manifest |
| Background work and precise times | `queue`, `timer` |
| Mail | `mail` |
| Groups and their members | `group-api` |
| Vocabularies the plugin owns | `vocabulary` |

A manifest that names a kernel table in `db_tables` or under `[config] tables`
is refused when it is read, with an error that names the plugin and the table. A
migration that says `CREATE TABLE IF NOT EXISTS` with a kernel table's name still
runs, so a table can move from a plugin to the kernel, and gives the plugin no
access.

The kernel's parser does not read every statement as PostgreSQL does, so a few
shapes are refused (`ERR_DDL_REJECTED`, -11) over the plugin's own tables too:
`ONLY` before a table's name, the `TABLE name` command, a reserved word used as a
name or a label without quotes or `AS`, a comment or a quote written directly
after an operator the parser reads on from (`&>'a'`), a string continued on the
next line, and a name with Unicode escapes (`U&"..."`). The host log says which.

The only way past the rule is one entry in `EXCEPTIONS`
(`crates/kernel/src/plugin/db_policy.rs`): one plugin, one table, to read or to
write, with the reason beside it. It exists for shipped plugins that no host
interface serves. The tables that hold secrets or grants (`PROTECTED_TABLES` in
the same file) stay closed to raw SQL for every plugin, exceptions included.

The admin plugin listing shows the tables each manifest declares beside its raw
SQL mark.

## `site_tables`

On a hosted network one install serves many sites. A table listed here holds
rows that each belong to one site, and the kernel keeps them apart:

- After the plugin's migrations run, on every start, the kernel gives each
  listed table a `tenant_id` column (the network tenant by default, so every
  existing row and every row of a single site is the network's, as before),
  an index on it, and every unique key and unique index rebuilt to lead with
  it. The primary key is left as it is.
- On a site's own host, a structured `db` call (`select`, `insert`,
  `insert-many`, `update`, `delete`, `upsert`, `batch`) over the table reads
  only that site's rows and stores that site: an insert's `tenant_id` is the
  site's whatever the plugin sent, an update or delete reaches the site's rows
  only and may not set `tenant_id` (-14), and an upsert's conflict is the
  site's row of the key. Off a site's host nothing changes.
- On a site's own host, raw SQL naming the table is refused (-16) until raw
  SQL is scoped too (BG54b). The exception is the four tables whose triggers
  store each row's item's site (`book_page`, `item_translation`,
  `editing_lock`, `doc_ingest_status`): their plugins' raw SQL reads and
  writes them by item on a site's host as it did before they were declared.
- On a site's own host, a structured write to one of those four tables that
  names an item the site does not hold is refused (-60): the trigger would
  store that item's site.

Each listed table must also be in `db_tables` and be created by the plugin's
own migrations, in lowercase; a kernel table cannot be listed. A table in `db_tables`
needs the `db` host interface unless it is also in `site_tables`: a plugin
whose tables only the kernel reads and writes declares them per site without
`db`, as `trovato_content_translation` does. A unique key widens to
`(tenant_id, ...)`, so the plugin's own raw `ON CONFLICT (...)` over such a
key must name `tenant_id` too; a structured upsert finds the widened key by
itself. The old key is gone once the kernel widens it, so a release that
first lists a table with a unique key also ships its raw conflict targets
with `tenant_id`, and the previous release of the plugin, which names the
old key, cannot run against the widened table: list such a table in a
release that is not served beside the one before it.

The kernel's own per site tables (items, comments, categories, aliases,
menus, tiles, files, redirects, group types and the rest) are scoped the
same way on a site's host without being listed, where a group type or a
gather whose `tenant_id` is `NULL` is the network's: read by every site,
written by none.

An operator whose plugin ran on one site before it listed a table moves the
network's rows onto that site with
`trovato plugin site-tables <plugin> --assign <site>` (`--dry-run` counts
and writes nothing), allowed when the plugin is `operator_assigned` to that
site alone. The design is "Plugin storage per site" in
[hosted-tenancy.md](design/hosted-tenancy.md#plugin-storage-per-site).

## `raw_sql`

> `raw_sql` lets a plugin run SQL the kernel does not compile: it can read and
> write other plugins' tables, and any kernel table opened to that plugin, with
> no viewer, stage or language applied, so grant it only to a plugin you trust
> with that data, and only when the query seam and the structured `db` writes
> cannot express what it does.

What the kernel still checks on a raw statement: it is parsed as PostgreSQL and
judged as a tree, `query-raw` takes one read and runs in a `READ ONLY`
transaction, `execute-raw` takes one `INSERT`, `UPDATE` or `DELETE`, neither may
name a table [closed to the plugin](#kernel-tables) or call a function that changes session state or reads
the server's files, and a statement that does not parse is refused. What it does
not check is which rows the statement reads: unpublished items, other stages,
fields a visitor may not see. That is the risk an administrator takes on.

**A listing that shows items must pass their ids through `visible-items`.** A
plugin that finds items with `query-raw` (it needs a join on its own table or a
filter on a JSON field) has applied no access rule to them. Before it renders a
title, a link or a count, it hands the ids to `host::visible_items(&ids, "view")`
(`item-api` `visible-items`), which returns, in the order given, the ids the
current viewer may open by the same rule the item page applies; ids that name no
item are dropped, and at most 1,000 go in one call (more is `ERR_ITEM_VISIBLE_IDS_TOO_MANY`,
-68). Declare `item-api` in `host_interfaces`. Used on a page, it is one batched
read, not one per id. Over an administrator it returns every id that exists.

What still needs it, because Gather will not compile it: recursive CTEs, window
functions, extension operators, and locking reads such as
`FOR UPDATE SKIP LOCKED` in a writing CTE. A listing, a sitemap, an index sorted
by a field, a lookup by URL, a translation sync, an upsert, a batch insert and a
count per group do not: `plugins/test_site_queries` does all of them with no
`raw_sql`.

**Where a grant shows.** Every holder is visible in three places:

- the manifest, `raw_sql = true` under `[capabilities]`;
- the admin plugin listing (`/admin/plugins`), which marks each holder
  **raw SQL** and says above the table how many hold it;
- the boot log, one warning naming every loaded holder:
  `plugins holding raw_sql: SQL the kernel does not compile, with no viewer, stage or language applied plugins=trovato_scheduled_publishing`.
  It names the loaded (enabled) holders; the listing marks every holder on
  disk, enabled or not.

![The admin plugin listing: a note above the table counts the plugins holding raw_sql, each holder carries a raw SQL mark, and each plugin lists the tables it declares](images/plugin-listing-raw-sql.png)

The design, and why `raw_sql` stays one flag rather than a read and a write
grant, is [plugin-query-surface.md](design/plugin-query-surface.md) (D-60).

## Inbound provider events

The kernel receives signed provider events at `POST /_in/{endpoint}`, stores each
once and queues a job (queue `inbound`, payload `{"event": <id>}`) to the
endpoint's owning plugin on the routed tenant
([design](design/inbound-events.md)). The plugin calls to read an event and
maintain its routes arrive with B484b; nothing in a manifest enables the
intake yet.
