# Part 10: Best practices

Parts 1 to 9 built Ritrovo one step at a time. This part is the rules to take
to your next site. Each rule says what to do and why, and names the kernel code
that makes it true, as a path in the `jeremyandrews/trovato` repository and a
function or constant in it. Where Ritrovo gets a rule right or wrong, the
Ritrovo file is named too. Read the code when a rule surprises you.

## Configuration

**Keep every structural change in a config set under version control.** Content
types, gathers, roles, stages, tiles, menus, aliases and site variables are all
config entities, one YAML file each, named `{entity_type}.{id}.yml`.
`trovato config export <dir> --clean` writes the set and removes files for
entities that no longer exist, and import reads it back. The list of entity
types, and the order they import in, is `ENTITY_TYPE_ORDER` in
`crates/kernel/src/config_storage/yaml.rs`. Ritrovo's `demo/config/` is such a
set ([Part 2](part-02-ritrovo-importer.md)).

**Import the whole set, dry run first.** `trovato config import <dir> --dry-run`
parses every file, checks it against its schema and resolves every reference it
makes, then stops before writing anything. The real import runs the same checks
first, and if one file fails, it names every failing file and writes nothing
(`import_config` in `crates/kernel/src/config_storage/yaml.rs`, which returns
`ConfigImportFailed`). Import is all or nothing on bad input, but not on a
failed write: once the checks pass, entities are saved one at a time, so a
database error partway leaves the earlier writes in place. Saves are upserts,
so the fix is to run the import again.

**Write a role's permissions in its file.** A role file that lists
`permissions` replaces the role's grants and revokes any it does not name. A file
with no `permissions` key leaves the grants alone (`RoleExport` and the role
grant pass in `import_config`, same file).

**Set registration with `user_registration`.** The setting takes `open`,
`approval` or `admin_only`. The old boolean `allow_user_registration` is read
only as a fallback, and any save of the site settings form removes it; a site
that sets neither is admin only (`RegistrationMode`, `USER_REGISTRATION_KEY`
and `LEGACY_REGISTRATION_KEY` in `crates/kernel/src/models/site_config.rs`).
Ritrovo's `variable.allow_user_registration.yml` still uses the boolean
([Part 6](part-06-community.md)).

**Never put a secret in a config file.** Export writes secrets as
`env:TROVATO_SECRET_...` references, and import refuses a file that holds a
secret in the clear (`import_config_with_env`, same file). AI keys follow the
same rule; see [AI](#ai).

## Config or plugin

**Model structure in config; write a plugin only for behaviour.** Content types,
gathers, roles, stages, tiles, the workflow and the URL alias patterns are all
in `ENTITY_TYPE_ORDER` (`crates/kernel/src/config_storage/yaml.rs`), so none of
them needs code. A plugin is for what config cannot say: reacting to an item
being saved, serving a route, running a queue or a cron task. The taps a plugin
can implement are `KNOWN_TAPS` in `crates/kernel/src/plugin/info_parser.rs`.
Ritrovo's importer is a plugin because it fetches and parses a remote feed on a
schedule; its stages and gathers are config.

**A plugin's own settings can still be config.** A plugin that names tables
under `[config] tables` in its manifest has their rows exported and imported
with the rest of the set (`PluginConfigDecl` in
`crates/kernel/src/plugin/info_parser.rs`, `plugin_tables` in
`crates/kernel/src/config_storage/yaml.rs`).

## Content types

**Pick each field's machine name once and keep it.** A field's name is its key
in every item's stored fields, every gather filter and sort, every template and
every search weight. The kernel has no rename: editing a field changes its
label, whether it is required, its cardinality, its filterable setting and, for
a category reference, its category, but never its name (`update_field`,
`set_field_setting` and `set_field_category` in
`crates/kernel/src/content/type_registry.rs`). Renaming means
a new field and moving the values yourself. [Part 1](part-01-hello-trovato.md)
has you use Ritrovo's names for this reason.

**Index the fields you filter or sort on, and no others.** A field marked
"Filterable and sortable" (`filterable` in its settings) gets an index and
statistics of its own, and a trigger copies it into `item.filter_values` on
every write. The kernel indexes a field that does not say either way when a
registered gather filters or sorts on it, and not otherwise (`is_marked` and
`SETTING` in `crates/kernel/src/gather/field_index.rs`). So leave the setting
unset in config and let the gathers decide (saving a field's edit form sets it
one way or the other, `edit_field_submit` in
`crates/kernel/src/routes/admin_content_type.rs`), tick it for a field you know
you will filter on, and set it to false only for a field a gather uses on a type
too small to need an index. Ritrovo's `item_type.conference.yml` sets it on no
field and lets its gathers decide.

## Roles

**Grant the least that does the job.** Give each role the permissions its
people need and nothing else. `access administration pages` opens `/admin`
and confers nothing inside it; every screen there asks for its own permission
(`KERNEL_PERMISSIONS` in `crates/kernel/src/models/role.rs`). Ritrovo's
`editor` and `publisher` roles are split so promoting and publishing are two
people ([Part 4](part-04-editorial-engine.md)).

**Administrator is a role with an every permission setting.** A user holding a
role with `is_admin` (the `administrator` role, by default) passes every item
access check before any permission is read (`check_access` in
`crates/kernel/src/content/item_service.rs`). Give that role to as few accounts
as you can, and do day-to-day work as a user with an ordinary role.

**Enable a plugin and restart before you grant its permissions.** The kernel
learns a plugin's permissions from its `tap_perm` when it boots with the plugin
enabled. Until then, a role file naming one fails import with "unknown
permission" (`known_permissions` and `validate_role_permissions` in
`crates/kernel/src/config_storage/yaml.rs`).
[Part 2](part-02-ritrovo-importer.md) hits this on `manage own subscriptions`.

## Stages

**Have one public stage.** The database refuses a second: the unique partial
index `uq_stage_visibility_public` on `stage_config (visibility) WHERE
visibility = 'public'` allows one row with `public`
(`crates/kernel/migrations/20260225000002_create_stage_config.sql`). Every other
stage is `internal` (signed-in users with access only) or `accessible` (by
direct address, not in listings). An anonymous visitor asking for an item on an
internal stage gets a 404 (`check_access` and `load_for_view` in
`crates/kernel/src/content/item_service.rs`).

**Land new content on an internal stage.** A new item with no stage lands on
the stage marked `is_default`, else Live (`StageView::default_stage` in
`crates/kernel/src/content/item_service.rs`). Move `is_default` to your intake
stage, and have importers name it: a plugin passes `stage` by machine name to
`save-item` (`crates/kernel/src/host/item.rs`). Ritrovo's importer lands every
conference on Incoming, but its `stage.0193a5a0-0000-7000-8000-000000000001.yml`
leaves the default on Live, and its own comment says a production site would
move it.

**Move items by workflow transitions.** The `workflow.editorial` variable lists
which permission may move an item from which stage to which. A user may make a
move only when a transition names that pair and they hold its permission; with
no workflow, only administrators move items (`Workflow` in
`crates/kernel/src/models/workflow.rs`, `may_move` in
`crates/kernel/src/content/item_service.rs`). Ritrovo's
`variable.workflow.editorial.yml` is the example
([Part 4](part-04-editorial-engine.md)).

**Moderate a content type the public reads.** With moderation on, a save over
a published item is a draft that waits beside it until someone with `use
editorial transition publish` publishes it; visitors keep seeing the published
version (`update_moderated` in `crates/kernel/src/content/item_service.rs`, the
permissions in `crates/kernel/src/content/moderation.rs`). Stages and
moderation are separate: a stage says where an item is in the flow, moderation
which version visitors see. Under moderation, a move of a published item by
someone who cannot publish is saved as a draft and does not move it, so moves
of published items belong to the publisher ([Part 4](part-04-editorial-engine.md)).

## Tiles, gathers and templates

**Make every list a gather.** A gather runs as the viewer, with the same stage
and item access as every other read, and a `gather_query` tile shows its first
rows in a region (`render_gather_tile` in `crates/kernel/src/services/tile.rs`).
Ritrovo does this wrong for its sidebar lists:
`tile.0193a5a0-0003-7000-8000-000000000001.yml` is a `custom_html` tile whose
body the importer's cron rewrites; its comment says that was because a
`gather_query` tile rendered nothing. On this kernel it renders the gather's
rows.

**Give each thing its own template, by suggestion.** The kernel picks the most
specific template that exists: `elements/item--{type}--{id}`, then
`elements/item--{type}`, then `elements/item` for an item, each before the
kernel's own `lens/full*` template at its level
(`ThemeEngine::item_suggestions` and `resolve_template` in
`crates/kernel/src/theme/engine.rs`), and `gather/query--{query_id}`, then
`gather/query--{format}`, then `gather/query` for a gather
(`render_gather_with_theme` in `crates/kernel/src/routes/gather.rs`). Ritrovo's
`item--conference.html` and `query--ritrovo.upcoming_conferences.html` follow
this rule ([Part 3](part-03-look-and-feel.md)).

**Keep markup in templates, not in config.** A `custom_html` tile's body is a
string in config, the same for every viewer, and kept apart from the theme
that styles it. When a tile needs markup, give it a template:
`elements/tile--custom_html--{machine_name}` replaces the body's rendering
(`render_custom_html_tile` in `crates/kernel/src/services/tile.rs`). Whatever
the body holds goes through its text format's sanitizer, `full_html` included
(`custom_html_body`, same file).

## Caching

**Write through the kernel and the caches look after themselves.** When the
item service saves an item, it drops the item from that server's item cache and
bumps the `Items` generation in Redis; every server polls the counters every
250 ms and clears a kind whose counter changed (`ItemService::invalidate` in
`crates/kernel/src/content/item_service.rs`, `bump` and `POLL_INTERVAL` in
`crates/kernel/src/cache/generation.rs`).

**A plugin's database write counts as writing through the kernel.** A plugin's
structured write, or its raw SQL, to `item`, `item_revision` or
`item_translation` clears the writing server's cached items before the call returns and bumps the `Items` generation, so every other server clears its
cached items within the 250 ms poll (`clear_and_bump_tables` in
`crates/kernel/src/host/db.rs`, `CacheKind::for_table` in
`crates/kernel/src/cache/generation.rs`). Other tables map to their own kinds
the same way. So leave `CACHE_TTL_ITEMS` at its default. Ritrovo's
`docker-compose.demo.yml` sets it to 10 seconds for a gap this kernel has
closed ([Part 8](part-08-production-ready.md)).

**Make every change through Trovato; if something else changed the database,
run `trovato cache clear`.** A row changed outside the kernel (a backup
restore, another program) bumps nothing, and the cached copy lives until its
TTL.
Items, users and categories default to 300 seconds
(`CACHE_TTL_ITEMS`, `CACHE_TTL_USERS`, `CACHE_TTL_CATEGORIES`), and the other
caches to `CACHE_TTL`, 60 (`CacheConfig::from_env` in
`crates/kernel/src/config.rs`). `trovato cache clear` bumps every kind and waits
for the servers to see it (`clear_everywhere` in
`crates/kernel/src/cache/mod.rs`). `config import` does this on its own.

**Do not plan on a plugin cache.** The WIT declares a `cache-api`
interface (get, set, invalidate by tag; `crates/kernel/src/host/cache.rs`), but
the plugin SDK has no binding for it, so a plugin cannot call it
([Caching](../plugin-development.md#caching)).

## Search

**Weight the fields people search.** Each field gets a weight from A (highest)
to D. The title is always A; every text field of the type is indexed, at D
unless you configure it; and a configured field gets its weight
(`SearchService::configure_field` in `crates/kernel/src/search/mod.rs`,
`item_search_vector` in
`crates/kernel/migrations/20261128000001_comment_subject.sql`). A field of
another type, such as Blocks, is indexed only if you configure it, and then
only a plain string counts: a value stored as blocks adds nothing at any
weight (`item_search_vector`; `searchable_fields` and `field_plain_text` in
`crates/kernel/src/cron/pagefind.rs`). Ritrovo weights the city, the country
and `field_topic_names` (the topic names its importer writes into each
conference) C, and the description B, which counts only for a description
saved as a plain string, such as one sent through Part 5's submission form
(`search_field_config.*.yml`, [Part 9](part-09-ai-and-search.md)).

**Grant `search content` to the roles that should search.** `/search` and the
JSON search both ask for it, and refuse everyone else
(`SEARCH_PERMISSION` in `crates/kernel/src/routes/search.rs`). Results come from
Live, or, for a holder of `use stages`, from the stage their session works in
with Live beneath it (`read_stages` in `crates/kernel/src/routes/helpers.rs`).
Ritrovo grants it to the anonymous role, so visitors search.

## Translation

**Store a translated alias without the language prefix.** The language
middleware strips `/it/` from the address and records the language before alias
lookup runs, so the lookup is for `/conferenze` in Italian, and an alias stored
as `/it/conferenze` never matches (`negotiate_language` in
`crates/kernel/src/middleware/language.rs`, `lookup_alias` in
`crates/kernel/src/middleware/path_alias.rs`). Ritrovo's Italian
`url_alias.*.yml` files are stored this way
([Part 7](part-07-going-global.md)).

**Write the item in the default language and the rest as translations.** The
kernel lays a translation over an item only when the request is not in the
default language, so an item stored in Italian with an English translation
never shows the English (`view_item` in `crates/kernel/src/routes/item.rs`,
`apply_translation_overlay` in `crates/kernel/src/routes/helpers.rs`).
Ritrovo's Italian seed keeps each item in English for this reason
([Part 7](part-07-going-global.md)).

**Draw interface text through `t`.** An imported `.po` file reaches only
strings a template writes with `t` or the kernel passes to `translate`
(`crates/kernel/src/i18n.rs`); a label typed as plain text in a template stays
in the language it was typed in. Ritrovo's templates write English literals,
so its `it.po` changes only the kernel's own strings
([Part 7](part-07-going-global.md)).

**Expect search to read items, not their translations.** The search vector is
built from the item's own title and fields, with the `english` configuration
whatever its language (`item_search_vector` in
`crates/kernel/migrations/20261128000001_comment_subject.sql`), and the browser
index reads the same item rows. Neither reads `item_translation`, so a word that
appears only in a translation is not found: on this site `Parigi`, from
EuroRust 2027's Italian title, finds nothing. Server search finds Italian text
stored on an item by its exact words, not by their stems. The browser index
files an item under its own language and stems it as that language
(`crates/kernel/src/cron/pagefind.rs`).

## AI

**Keep keys in the environment only.** A provider stores `api_key_env`, the
name of an environment variable, and the kernel reads the key from it on each
call (`AiProviderService::resolve_api_key` in
`crates/kernel/src/services/ai_provider.rs`). A plugin never sees the key: the
kernel injects it and makes the request (`crates/kernel/src/host/ai.rs`).
Ritrovo's `variable.ai_providers.yml` names `RITROVO_ANTHROPIC_API_KEY` and holds
no key.

**Disable a provider until its key is set.** The kernel calls an enabled
provider whether or not its variable is set, so a site with no key sends item
text and visitors' queries out and gets 401s back; it never picks a disabled
provider (`resolve_provider` in `crates/kernel/src/services/ai_provider.rs`).
A variable set to the empty string counts as set, so never write `KEY=` with
nothing after it (`resolve_api_key`, same file). Ritrovo ships both providers
enabled ([Part 9](part-09-ai-and-search.md)).

**Put a budget line on every role that can call AI, and never a zero.** With no
budget config, or no line for a member's roles, a call is unlimited. A member
gets their own override if they have one, else the highest limit among their
roles, and a role whose limit is 0 makes every member of it unlimited
(`check_budget` and `resolve_role_budget` in
`crates/kernel/src/services/ai_token_budget.rs`). Give every provider an
`authenticated` line, which covers every signed-in member, and an
`anonymous user` line if visitors hold `use ai`. The chat route checks `use ai`
and `use ai chat`, then its hourly rate limit, then the budget
(`crates/kernel/src/routes/api_chat.rs`). Ritrovo's
`variable.ai_token_budgets.yml` does this, daily, in deny mode
([Part 9](part-09-ai-and-search.md)).

## Plugins

**Declare the fewest capabilities.** A manifest with no `[capabilities]` gets no
host interface, no tables and no raw SQL; one with `[capabilities]` gets exactly
what it names (`PluginCapabilities` in
`crates/kernel/src/plugin/info_parser.rs`). A plugin's structured database calls
reach only the tables its own migrations create and those it lists in
`db_tables`. Declare `mail_users` only for a plugin that mails members: with it
and `mail` in `host_interfaces`, `send-to-user` mails any member by id
([Part 6](part-06-community.md)).

**Refuse in validation, not in presave.** `tap_item_presave` can change a
save's fields but cannot stop it: the kernel merges what the tap returns and
saves (`update_moderated` in `crates/kernel/src/content/item_service.rs`). A
rule that must say no goes in `tap_form_validate`, which the kernel's item
forms run with the form ids `item_add_{type}` and `item_edit_{type}`
(`crates/kernel/src/form/service.rs`, the ids in
`crates/kernel/src/content/form.rs`), or in a plugin form's own handler. Check
on the server what the browser checks. Ritrovo's `ritrovo_cfp` checks a CFP's
dates in presave, so it can only log ([Part 5](part-05-forms-and-input.md)).

**Write a field in its own shape.** Each field type has a stored shape: a Blocks
field is a list of blocks, and a long text field holds its value with its text
format. The kernel's edit form builds each field's widget from that shape
(`field_elements` in `crates/kernel/src/content/form.rs`, `FieldType` in
`crates/plugin-sdk/src/types.rs`). A plugin that writes a Blocks field as a
plain string leaves a value the edit form cannot read, and saving the form
erases it. Ritrovo's `ritrovo_forms` stores a submission's description that way
([Part 5](part-05-forms-and-input.md)). On this kernel the right shape costs
search: text saved as blocks is in neither search ([Search](#search)). Keep the
shape anyway, and put the words people search for in a text field, such as the
conference's Summary.

**Avoid `raw_sql`.** The kernel parses and checks every raw statement and
refuses one that names a kernel table, to read or to write
([Kernel tables](../plugin-capabilities.md#kernel-tables)) or calls a function that is not
[listed](../plugin-capabilities.md#functions-raw-sql-may-call). The importer is one of
the few plugins with an exception, for `item`
(`EXCEPTIONS` in `crates/kernel/src/plugin/db_policy.rs`). A raw write to `item` also skips the item
service: no taps, no revision, no alias. It does clear the item caches
([Caching](#caching)).

**Write items through `item-api`.** `save-item` goes through the item service
exactly as a person's edit does (`crates/wit/kernel.wit`). From cron or the queue
worker, declare `item_background`, and the kernel binds the item service for
those calls (`background_services` in `crates/kernel/src/cron/mod.rs`). Ritrovo's
importer is the counter-example: `insert_conference` in
`plugins/ritrovo_importer/src/lib.rs` uses a raw INSERT because, its comment
says, the queue worker had no item service. This kernel has one.

## Security

**Set `SITE_URL` to the address people use.** Passkeys are bound to it, and
every absolute link (mail, feeds, the sitemap, canonical links) is built from
it. Unset, it is `http://localhost:{PORT}` (`Config::from_settings` in
`crates/kernel/src/config.rs`, `build_webauthn` in
`crates/kernel/src/services/webauthn.rs`). A passkey made at one address is
refused at another ([Part 6](part-06-community.md)).

**Leave `COOKIE_SECURE` at its default behind TLS.** The values are `always`, the
default, and `never`; there is no `auto` (`CookieSecure` in
`crates/kernel/src/session.rs`). `never` is for plain `http://` on a development
machine, as in Part 1. The kernel refuses to start with `never` when `SITE_URL`
is `https://`, or with `COOKIE_SAME_SITE=none` (`cookie_secure_from` in
`crates/kernel/src/config.rs`).
[Part 8](part-08-production-ready.md#the-session-cookie) says when to remove
it: the day you serve the site over HTTPS.

**Set `TRUSTED_PROXIES` to your proxy, and only your proxy.** Unset, it trusts
no one: the socket peer is the client and `X-Forwarded-For` is ignored. Set, the
kernel reads `X-Forwarded-For` only from a listed peer. It reads the header
right to left and skips the listed hops. It believes `X-Forwarded-Proto` only
from a listed peer too, and that is what turns on `Strict-Transport-Security`
(`resolve_client_addr` and `forwarded_https` in
`crates/kernel/src/client_addr.rs`). Rate limits, sign-in lockout and the audit
log all use this address. Behind a proxy with it unset, every visitor shares the
proxy's address and its rate limit. A range wider than your proxies lets a
client pick its own address.

**Leave the CSP enforcing.** It cannot be turned off. `CSP_REPORT_ONLY` sends
it as report-only, for watching a change before it blocks, and `CSP_REPORT_URI`
adds a report address (`SecurityHeaders` and `DEFAULT_CSP` in
`crates/kernel/src/middleware/security_headers.rs`). The policy refuses inline
scripts and `on*=` handlers, so put JavaScript in files under `static/js/` and
pass data in `<script type="application/json">` elements.

## Performance

**Index the fields your gathers filter and sort on.** See
[Content types](#content-types). Until a field's index is built, a gather reads
it from `item.fields`, which gives the same answer without the index
(`crates/kernel/src/gather/field_index.rs`).

**Narrow a gather by stage and status in its definition.** When a plugin
implements `tap_item_access` (`trovato_blog` does), or the
gather is not `stage_aware`, the kernel checks
item access on each row after it fetches it. It fetches candidates in growing
windows until the page is full, but stops after
`GATHER_ACCESS_MAX_SCAN` candidates (default 1000) or `GATHER_ACCESS_MAX_ROUNDS`
rounds (default 6), and then serves a short page (`GatherAccessConfig` in
`crates/kernel/src/gather/access.rs`, `fetch_access_filtered` in
`crates/kernel/src/gather/gather_service.rs`). A `stage_aware` gather puts the
stage in the SQL, so the candidates are rows the viewer can mostly see
(`add_stage_filter` in `crates/kernel/src/gather/query_builder.rs`). Ritrovo's
`gather_query.ritrovo.upcoming_conferences.yml` is stage aware; without it, a
signed-in member who cannot see Incoming would have the upcoming Incoming
conferences fetched and refused one by one, and could get a short or empty page
once the 1,000-candidate cap ran out. Raise the cap
only when you have measured a short page, since each candidate is an access
check.

## Operations

**Let the built-in cron run, at one interval.** The kernel runs cron itself
every 300 seconds by default (`DEFAULT_CRON_INTERVAL_SECS` in
`crates/kernel/src/cron/mod.rs`). Change it on the cron report, where it is the
`cron_interval_secs` site setting, or with `CRON_INTERVAL_SECS`, which wins
outright; `0` turns it off (`read_scheduler_config`, same file). `/cron/{key}`
still works and shares the run's Redis lock, so an external caller and the
scheduler skip each other rather than run twice. You do not need one. Ritrovo's
`demo-cron.sh` predates the built-in scheduler.

**With more than one server, migrate as its own step.** Every migrator takes
one Postgres advisory lock, so two servers starting at once migrate one at a
time (`MigrationLock` and `MIGRATE_LOCK_KEY` in `crates/kernel/src/migrate.rs`,
`run_migrations` in `crates/kernel/src/db.rs`). `MIGRATE_ON_START` defaults to
true, which migrates on start. Set it to false and run `trovato migrate` before
the rollout; `serve` then answers only the probes, not ready, until the schema
it needs is there, and other commands refuse to run on a schema behind them
(`wait_for_schema` and `prepare_schema_for_cli` in `crates/kernel/src/main.rs`).
`trovato migrate --status` and `--dry-run` change nothing.

**Put tokens on health details and metrics.** Without a token, `/health` tells
a remote caller only the status word, and `/metrics` answers 404 to everyone but a
loopback caller with no forwarding header. `HEALTH_TOKEN` and `METRICS_TOKEN`,
each at least 32 characters, open them from anywhere to a bearer of the token
(`crates/kernel/src/routes/health.rs`, `is_operator` there;
`crates/kernel/src/routes/metrics.rs`). Generate them with
`openssl rand -hex 32` ([Part 8](part-08-production-ready.md)).
