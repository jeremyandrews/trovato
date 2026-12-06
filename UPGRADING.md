# Upgrading

What an operator has to know or do before moving a running site to a newer
version. Only versions that need something are listed; a version that is not
here needs nothing beyond the ordinary upgrade.

Each entry says what changed, who it affects, and how to find out whether that
is you **before** you upgrade.

## Page builder access

**Who this affects:** every site. Fresh installations enable the
`trovato_page_builder` plugin and get a Landing page content type. An existing
site keeps the plugin state it recorded; a site that never recorded one gets
the new default and so the plugin enabled.

**What changed:** changing a layout now takes the `use page builder`
permission on the item form, on the component list the editor loads
(`GET /api/v1/page-builder/components`) and on every item write, whether or
not the plugin is enabled. Without it, an editor sees the layout read only and
can still change the title and other fields: the stored layout is kept. A
tool write that changes the layout is refused with an error on the field.

**The grant:** the upgrade grants `use page builder` once to every role that
holds `create content`, `edit own content`, `edit any content`, a
`create <type> content` permission, or an `edit own <type>` or
`edit any <type>` permission, so no such role loses a layout it could edit.
Administrators hold every permission already. A role whose edit access comes
only from a plugin rule (a blog author's right to edit their own post, for
example) is not granted it: select **use page builder** for that role on the
People permissions screen and save.

**To find out before upgrading** which roles the grant leaves out, list them;
any role here whose members edit layouts through a plugin rule needs the
permission granted by hand:

```sql
SELECT name FROM roles r WHERE NOT EXISTS (
  SELECT 1 FROM role_permissions p WHERE p.role_id = r.id AND (
    p.permission IN ('create content', 'edit own content', 'edit any content')
    OR p.permission LIKE 'create % content'
    OR p.permission LIKE 'edit % content'
    OR p.permission LIKE 'edit own %'
    OR p.permission LIKE 'edit any %'));
```

**To keep the old behaviour:** run `trovato plugin disable trovato_page_builder`
to keep the plugin off (no Landing page type, no "Page layout" field choice),
and grant `use page builder` to `authenticated user` to give every signed in
editor the layout editor as before.

## Upgrading with no downtime, and rolling back

These hold for every release from the one that added `trovato migrate` on.
The design is [docs/design/upgrades-and-probes.md](docs/design/upgrades-and-probes.md);
the step by step procedure is [docs/deployment/upgrades.md](docs/deployment/upgrades.md).

### Expand, then contract

**Every migration leaves the previous release working.** While the migration
step runs, the previous release is still serving. After it, the previous
release is what a rollback redeploys. A migration that breaks it turns an
upgrade into an outage and a rollback into a restore from backup.

Fine at any time (expand):

- a new table, view or function;
- a new column that is nullable or has a `DEFAULT`;
- a non-unique index on an existing table built `CONCURRENTLY`, as the only
  statement of a kernel migration whose first line is `-- no-transaction`
  (Postgres runs a file of several statements as one transaction block, where
  `CONCURRENTLY` fails), and without `IF NOT EXISTS`. A failed or cancelled
  build leaves an INVALID index under its name; the retry then fails on it
  loudly, and the fix is `DROP INDEX CONCURRENTLY <name>;` by hand (the name is in
  the error), then
  `trovato migrate` again. (Plugin migrations always run in one transaction,
  so a plugin index on an existing table needs a contract marker. A `UNIQUE`
  index on an existing table is a new constraint and needs one too.)
- inserting or updating rows the previous release reads the same way.

Only in a later release, after no released code reads or writes the object
(contract): dropping a table, column, view, function, type, index or constraint
(the previous release's `ON CONFLICT` writes need its unique ones); renaming a table
or column; changing a column's type; `SET NOT NULL`; adding a `NOT NULL` column
without a `DEFAULT`; removing a column's `DEFAULT`; adding a constraint;
`TRUNCATE`; a plain or unique `CREATE INDEX` on a table that already exists. A
`DROP INDEX CONCURRENTLY`, like a concurrent build, needs a `-- no-transaction`
kernel file of its own.

A rename takes three releases:

```sql
-- 0.108.0: add the new column; 0.108.0's code writes both and reads the old one.
ALTER TABLE item ADD COLUMN summary TEXT;
UPDATE item SET summary = teaser WHERE summary IS NULL;   -- if it is small; see below

-- 0.109.0's code reads `summary` only. No migration.

-- 0.110.0: drop the old column, naming the release that stopped using it.
-- trovato:contract 0.109.0: item.teaser unread since 0.109.0
ALTER TABLE item DROP COLUMN teaser;
```

A `NOT NULL` column: add it with a `DEFAULT` (fast on Postgres 11 and later),
or add it nullable, backfill, and add the constraint in a later release with a
marker.

**Backfills.** A migration that rewrites rows runs while the site serves.
Keep it to about one second of row locks on any table the site writes,
measured on the largest install. Anything bigger goes in batches of at most
1000 rows, each its own short transaction, from cron or the queue. Add the
column in one release, backfill, then constrain or drop in a later one.

**The rule is checked.** `cargo test -p trovato-kernel --lib migration_rule`
(run by `./scripts/pre-commit-check.sh` and CI) refuses a contract statement in
a new kernel or plugin migration unless the comment lines at the top of the
file carry `-- trovato:contract <release>: <reason>`, naming a release older
than the one being built (the checker cannot see tags; whether that release really stopped
using the object is the reviewer's question).

**When a release cannot keep the previous one working**, name the migration
`<version>_incompatible_<description>.sql`. Older binaries refuse to start on a
schema that holds it (with `MIGRATE_ON_START=false`, to become ready), so that
release needs planned downtime and
cannot be rolled back by image. Its `UPGRADING.md` entry must say so.

### Rolling back

**Redeploy the previous image or binary. Never roll back the schema.** There
are no down migrations. The previous release runs on the newer schema: it
accepts migrations it does not know unless one is marked incompatible.

- Kubernetes: `kubectl rollout undo deployment/trovato`, then
  `kubectl rollout status deployment/trovato`.
- One server: reinstall the previous binary and restart it. With the default
  `MIGRATE_ON_START=true` it finds nothing to apply and starts.

When the newer release is fixed, upgrade again. Its migrations are already
applied, so `trovato migrate` finds nothing to do.

## Unreleased

### The tracing target is now `trovato::telemetry`

**Who is affected:** an operator whose `RUST_LOG` or `EnvFilter` directive, or
whose log or collector rule, names the old target (the old design name).
**Check before you upgrade:** search your configuration for that old target.

**What changed.** The kernel's telemetry spans use the tracing target
`trovato::telemetry` instead. Change `RUST_LOG=<old target>=trace` to
`RUST_LOG=trovato::telemetry=trace`, and any collector rule that matched the
old target the same way. A rule left on the old target matches nothing and
fails silently. See [docs/tracing.md](docs/tracing.md).

### Search takes `type` and `sort`; plugins get `search-items`

`/search` and `GET /api/v1/search` now read `type` (repeat it or give a comma
list) and `sort` (`relevance`, `newest`, `oldest`, `title`). Existing `q` and
paging URLs behave as before. Nothing to migrate.

A request that carries `type` or `sort` is answered by the server, never by the
in browser Pagefind index (which holds neither), so the filter form is on the
server results page; the pager keeps every parameter.

- **Sites with a custom `search.html`.** The kernel template now renders a
  filter form after the search box and builds its pager links from
  `pager_query`. A site template that is not updated keeps working, but shows no
  controls and its pager links drop `type` and `sort`. To offer them, render the
  new context values: `type_options` (`name`, `label`, `checked`),
  `sort_options` (`value`, `label`, `selected`), `filters_active`, `limit_param`
  (the page size when it is not the default, kept as a hidden field) and
  `pager_query` (every pair of the request except `page`; print it as
  `/search?{{ pager_query }}&page={{ next_page }}`). Copy the form from the
  kernel's `templates/search.html`; it is a GET form with a fieldset and
  legend, labelled controls and no script.
- **Plugin authors.** The new `search-items` call (`trovato_sdk::host::search_items`,
  `item-api` interface) runs the site search as the acting user with the access
  rules of `/search`, restricted by content type or by a list of item ids (at
  most 10,000; more is `ERR_ITEM_SEARCH_IDS_TOO_MANY`, -67). It is additive: a
  plugin that does not use it is unaffected.

### API tokens carry scopes; existing tokens become read only and expire within a year

What changed: every API token now has a grant, a set of scopes (`content:read`, `content:write`, `full`), an optional tool allowlist, an `apply` bit and an expiry of at most one year. A token reaches only what its user's permissions and its scopes both allow, and a token without `full` is never an administrator and is refused account management (`/api/tokens`, `/user/...`), every `/admin` page and `/oauth/authorize`; an allowlist holds at most 32 exact names or `<owner>_*` patterns. A token that is revoked, expired or whose owner is blocked is refused on its next request, and the MCP server no longer caches permissions for a session.

Who is affected: every site with API tokens or MCP clients. The migration (`20261231000700_api_token_scopes.sql`) gives each existing token `content:read`, no `apply`, no allowlist, and an expiry one year from the migration (an earlier expiry is kept; a token that never expired now does). A script that wrote, administered or managed tokens through a token breaks: its writes are refused, and `apply` is off.

How to find out: `SELECT name, user_id FROM api_tokens;` lists them. After the upgrade, issue a replacement at `/user/tokens` (or `POST /api/v1/tokens` from a `full` token or a browser session) with `{"name": "...", "scopes": ["content:write"], "apply": true, "expires_in_days": 90}`; use `full` only for a client that must administer the site or manage tokens. Rolling back to the previous release ignores the new columns, so a rolled back token acts as its whole user again.

### A Markdown text format, and ODT uploads

**Who is affected:** every site; nothing existing changes. **Check before
you upgrade:** nothing to look up.

**What changed.** A built in text format `markdown` is added, rendered by the
kernel's Markdown renderer and cleaned by its Markdown sanitizer, with the
permission `use markdown`. The upgrade grants that permission to every role
that holds `use filtered_html`, so those editors see Markdown in the format
selector; grant it to other roles on the permissions screen. A site that
already made its own format named `markdown` keeps that row but gets no grant for it; `markdown` is now a reserved built in name, so rename or recreate it. OpenDocument
text files (`.odt`) can be uploaded; HTML still cannot. Plugins that declare the
new `doc-convert` host interface can convert a stored DOCX, ODT, PDF or text
file to Markdown (see `docs/plugin-capabilities.md`); the optional site config
key `doc_convert` sets its limits.

### The largest upload is configurable

**Who is affected:** every site; nothing changes unless you act. **Check before
you upgrade:** nothing to look up. A site that sets nothing accepts 10 MiB per
file, exactly as before.

**What changed.** The 10 MiB limit was a constant. It is now the ceiling,
`UPLOAD_MAX_FILE_SIZE` (bytes, or a `KiB`, `MiB` or `GiB` suffix; default
`10MiB`), and the server refuses to start when it is above `1GiB` or is not a
size. Under it, an administrator can set lower limits on `/admin/config/media`:
site wide, per file type group and per role. No limit there can be above the
ceiling, and the forms say so. Config import holds a file to the ceiling only.

**Memory.** An upload is held in memory while it is read and checked. Raise
`UPLOAD_MAX_FILE_SIZE` only as far as concurrent uploads times the ceiling fit
in the memory of the process; `INSTALL.md` has the variable.

**`trovato import`.** A `file` record over the limit of its owner and type is
now refused on its own, the rest of the file is imported, and the command exits
nonzero. Before, no size was checked. `--skip-upload-limits` registers such a
file with a warning. A migration that brings in files over 10 MiB needs the
ceiling raised or that flag.

**No migration, no new table.** The limits are one `site_config` row,
`upload_limits`. Rolling back the binary leaves the row unread.

### Groups are per blog: planned downtime

**Who is affected:** anyone who upgrades by rolling image replacement rather
than planned downtime, anyone running `TENANT_RESOLUTION_METHOD=host`, and
anyone with their own SQL that writes `group_type` with `ON CONFLICT
(machine_name)` or reads the group tables from a plugin on a blog's host.
Apart from such SQL, nobody running a single server with brief downtime at
each release needs to act; that SQL must be changed (below) whatever the
downtime.

**What changed.** Hosted tenancy part 7
([docs/design/hosted-tenancy.md](docs/design/hosted-tenancy.md)) makes
groups per blog. `20261231000100_incompatible_groups_per_tenant.sql` adds
`tenant_id` to `group_type` (NULL, a network type every blog sees, for every
existing row) and replaces its `machine_name` primary key with two partial
unique indexes, `(machine_name) WHERE tenant_id IS NULL` and `(tenant_id,
machine_name) WHERE tenant_id IS NOT NULL`. The previous release's group
type save names the old key as its `ON CONFLICT` arbiter, so it would fail
against the new schema; the migration is therefore named `_incompatible_`,
and older binaries refuse to start against it. It also adds `tenant_id` to
`group_relationship` (each existing row takes its group item's blog, so on a
single site every row stays on the default tenant), removes any stored link
of a group to an item on another blog (the item stays, outside the group),
adds a trigger refusing a relationship not on its group's blog or a grouped
item not on it, and adds an index on `(tenant_id, target_id, group_id)` for
memberships. On a single site groups
behave exactly as before. In `host` mode a plugin's own SQL over
`group_type`, `group_relationship`, `group_stats` or `group_membership_role`
is refused on a blog's host, so the `trovato_groups` directory, a group's
content tab and its counts show nothing there for now.

**What to do.** Take the site offline (or drain to maintenance mode) before
running `trovato migrate`, replace every server with this release's binary,
then bring it back. Rolling back after the migration means restoring from
backup, as with any `_incompatible_` migration. Change your own SQL that
writes `group_type` with `ON CONFLICT (machine_name)` to name
`(machine_name) WHERE tenant_id IS NULL`.

### Signed in users and members see at least what anonymous visitors see in a group (behavior change)

**Behavior change.** **Who is affected:** a site with a group type that is not
private and has an outsider role mapped from `anonymous user`.

**What changed.** Before, an outsider role mapped from `anonymous user`
reached only the anonymous visitor: a signed in user holds `authenticated user`
instead, and an active member holds only insider and individual roles. So a
public group the anonymous visitor could see answered 404 to a signed in person
who was not in it, and to a member whose site roles mapped no insider role. Now
what such a role grants is a floor every viewer holds in that type, signed in
or not, member, pending, invited or not a member, on the item page and in every
listing, search and Gather included. Private types are unchanged: outsiders get
nothing there.

**What to do.** Nothing, unless the site relied on the old behaviour to hide a
group from signed in users while showing it to anonymous visitors. Such a type
must be made private (`visibility` set to `private` at
`/admin/structure/group-types`); its members then see it through their insider
and individual roles.

**How to find out.** For each group type that is not private, look for an
outsider role whose site roles include `anonymous user`. Every permission it
grants is now granted to every viewer of that type's groups.

### `tap_field_access` input gains an optional `item` block; field decisions carry group roles

**Who is affected:** a plugin that implements `tap_field_access`, and a site
that enables one. Nobody else.

**What changed.** The `tap_field_access` input has a new optional field,
`item`, present when the decision is about a real item: `{ groups: [{ group_id,
group_type, relation, member, roles }] }`, the groups holding the item and the
viewer's roles in each. It is skipped when absent and has a serde default, so a
plugin built before it parses the input unchanged, and no existing field moved.
The stock `trovato_field_access_ref` plugin adds `group_role_rules` to its
`field_rules` (`{ "<item_type>": { "<field>": ["<group_type>/<role>"] } }`);
existing rules are unchanged.

The field access decision cache key now holds a hash of that block, so two
items whose groups or viewer roles differ never share an entry. Every key
changes: the cache is in memory, so nothing is migrated, and the first reads
after the upgrade each ask the plugins once.

**What to do.** Nothing. A plugin that wants per group tiers reads `item`.
Rebuild a plugin against the new SDK to get the typed `FieldAccessItem`.

**How to find out.** `git grep tap_field_access` in your plugins.

### Geocoding through a plugin: the `geo.geocode` slot, `geocode_cache`, `GEOCODE_CACHE_DAYS`

**What changed.** A plugin can now turn an address into coordinates through the
`geo.geocode` provider slot and the new `geo` host interface. One migration adds
the `geocode_cache` table (expand only: nothing reads it but the new service, so
the previous release ignores it and a rollback leaves it in place). Two settings
are new and both optional: `SLOT_GEO_GEOCODE` (`builtin` by default) and
`GEOCODE_CACHE_DAYS` (30).

**Who it affects.** Nobody, unless you choose a provider: with the default the
slot answers "not available", nothing is cached and no address leaves the site.
A site that sets `SLOT_GEO_GEOCODE=plugin:trovato_geo_nominatim` (or another
provider) sends the addresses its plugins ask about to that vendor, which is a
privacy decision to take first (see [docs/deployment/geocoding.md](docs/deployment/geocoding.md)),
and must set the plugin's `contact_email` variable for the public Nominatim.

**What to check first.** Nothing is required. A plugin you wrote that already
declares a host interface named `geo` is not affected either (the name was
refused before this release). To use it: enable the provider plugin, set
`SLOT_GEO_GEOCODE`, restart. A chosen plugin that is missing, disabled or does
not offer the slot stops the server at startup, naming it.

### A new plugin, `trovato_doc_ingest`, and the `administer doc ingest` permission

What changed: the plugin converts a document attached to an item (DOCX, ODT, PDF with a text layer) into Markdown in a long text field of the same item. It is off by default and its migration adds two tables of its own, `doc_ingest_mapping` and `doc_ingest_status`; no kernel table changes.

Who is affected: only a site that enables it. Enabling it registers the permission `administer doc ingest`, held by no role until you grant it (administrators hold it already). The admin page is at `/admin/config/content/doc-ingest`. See [Document ingest](docs/doc-ingest.md).

How to find out: nothing to check first. Rolling back to the previous release leaves the two tables unused.

