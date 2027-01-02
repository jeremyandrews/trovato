# Running many sites behind one proxy (host-based tenancy)

This is the operator half of [`docs/design/hosted-tenancy.md`](../design/hosted-tenancy.md).
Part 1 of that design is built: resolution, the `tenant_domain` table, and
per-site settings storage. A site's own value for a setting (its site name,
say) is stored and read through `SiteConfig::get_resolved_for_tenant`, but
pages still render the network's values until a later part reads the
request's site when building them.

Part 2 isolates content: in `host` mode a request on one site's host never
sees, lists, gathers, comments on, tags or edits another site's items,
revisions, comments, categories or tags, and everything written there is
stored for that site. Every gather is filtered to the request's site unless
its definition says `"network_wide": true`, and such a gather answers only on
`NETWORK_HOST`, never on a site's host. Every site's audit trail together is on
`NETWORK_HOST` only. Plugins that
read or write content through their own SQL (the in-tree series navigation
and book listings, say) name no site, so on a site's host their queries over
content tables are refused and those features show nothing there until
plugin storage is scoped per site.

Part 3 isolates the address and asset tables: two sites may each own the
same URL alias (`/about`), the same redirect source and the same menu link
path, and a request on one site never resolves, redirects through, lists,
serves or attaches the other's. Aliases, redirects, uploaded files (and the
references from items to them), menu links and tiles are stored with the
writing site's id. A file of another site answers `404` by URL, by id and as
an image derivative, exactly as a missing file does, and an item that
names it saves as if it named a file that does not exist: it holds no
reference to it. The redirect lookup cache and the navigation menu cache are
keyed by site (the redirect cache keeps its one shared 10,000 entry cap).
Existing rows stay on the main site. The menus plugins declare at startup
(the registry of built in and plugin menu routes) are the network's own and
are not per site until the startup routers are built.

Part 4 isolates caches, plugin storage and jobs. Every in-process cache
that holds one site's data answers a site only its own entries: the
permission cache (keyed by site and user, so what a user was found to hold
on one site is never answered on another), the field access, category and
tag, gather alias and distinct value caches, and, from part 3, the redirect
and navigation caches. The item cache keeps one entry per item, which is
globally unique, and answers it only on the item's own site. A write still
clears a cache kind for every site at once, as before. A plugin's cache
entries and tags are stored under `plugin:{tenant_id}:{plugin}:...` on a
site (the network keeps `plugin:{plugin}:...`), and its variables are stored
on the site that set them, read back from the site's own value or else the
network's. A queued job remembers the site it was enqueued from
(`plugin_queue.tenant_id`, and `tenant_id` in an embed job's payload) and
runs on that site; a job enqueued on `NETWORK_HOST`, from cron or from the
CLI is network wide, as every job was before. During a rolling deploy
(or after rolling back) a server still running the previous release claims
queued jobs without reading their site and runs them network wide, so let
the queue drain before the last old server stops, or keep `host` mode off
until every server runs this release. Settings revisions
(`config_revision`) carry the site they belong to and are listed only on
it.

Part 5 gives each site its own address and its own live routes. Every
absolute URL a site serves (its RSS and Atom feeds, its sitemap and the
`Sitemap:` line of its `robots.txt`, the canonical and Open Graph links of
its pages, and the item link in a comment notice) names the site's own
address, and its sitemap lists only its own items under its own aliases.
See "Site addresses" below. A gather saved on a site's host (at
`/admin/gather`, or through the API) is that site's own: its routes, its
feed and its `/gather/{id}` page serve on that site only, and another site
can neither see, overwrite nor delete it. A gather saved on `NETWORK_HOST`
or by an import without `--site` is the main site's own in the same way. What
the kernel and the plugins ship serves on every site, each listing its own
content, until the site changes it ("A site's gathers", below). Gather
routes, feeds, plugin API routes and owned vocabulary routes are rebuilt when a gather is saved
or deleted on any server, so a new route or feed serves without a restart:
at once on the server that saved it, within one cache poll (250 ms) on the
others, and within one gather reload (`CACHE_TTL_GATHER_QUERIES`) for a row
written straight to the table.

Part 6 makes search per site. A search on a site (the `/search` page, the
JSON search at `/api/v1/search`, the search the AI chat and the search tool
run, and a gather's similarity filter) finds and counts only that site's
items, by keyword, prefix or similarity, so its totals and pages count only
what that site shows. Item embeddings (`item_embeddings.tenant_id`, from the
item) are ranked per site; the embedding status counts and backfill at
`/admin/embed` cover the site's own items. Search statistics
(`search_query_daily`, `search_daily`) are counted on the site the search
was made on and reported at `/admin/reports/search` on that site only; the
main site reports its own searches. An AI assistant conversation belongs
to the site it was started on and is read and continued there only, and so
are the proposals it or a tool call made (`/admin/proposals` lists a site's
own); the chat's history in a session is kept per site. The
static search index (the Pagefind bundle the browser search loads) is **off
in `host` mode**: it is one bundle for the whole install and would show every
site's items on every other, so cron does not build it, nothing under
`/static/pagefind/` is served on any host, and the search page shows the
server's results without starting the browser search, which also means the
browser's AI overview and its facet filters (counts by type and date) are
not offered on the search page in `host` mode. The
server logs a warning saying so at startup, and cron empties the index's
change queue instead of draining it (requesting a full rebuild, for an
install that later leaves `host` mode). The search settings stay the
network's. The migration that makes the statistics per site is
`_incompatible_` (see `UPGRADING.md`): stop every server of the previous
release before it runs.

Part 7 makes groups per site. A site sees the network's group types (every
type saved on `NETWORK_HOST`, from the CLI or before this part) and its own
(saved on its own host), never another site's: another site's type is not
listed, not readable and cannot be used to create a group, and two sites may
each own a type of the same machine name with different settings. A site
cannot save or delete a network type, nor take a network type's name, and
the network cannot take a name a site owns. A group, the items in it and its
memberships all belong to the group's site: an item of another site cannot
be put in a group (refused exactly as a missing item is), another site's
group cannot be changed or read (refused exactly as a missing group is),
and a membership, whoever the member is, is stored on the group's site
(`group_relationship.tenant_id`). A group's counts, a member's list of
groups and the cached group grants behind every listing (keyed by site in
Redis) are per site. In every listing the site filter comes first and the
group rules only narrow what it admits. Deleting a site deletes its own
group types and, with its items, its groups. Group roles map from the
viewer's roles on the site (part 8, below). The migration is `_incompatible_`
(see `UPGRADING.md`): stop every server of the previous release before it
runs.

What each cache, Redis key family, plugin storage call and job is:

| Thing | Scope |
|---|---|
| Permission cache (`permissions.rs`) | per site, keyed `(site, user)` |
| Item cache (`content/item_service.rs`) | per site, keyed by item id, served only on the item's site |
| Field access cache | per site, keyed `(site, decision key)` |
| Category and tag list caches | per site, keyed `(site, category)` |
| Gather alias and distinct value caches | per site, keyed `(site, key)` |
| Gather definitions | the shipped ones once and each site's own, all in memory; a change on a site replaces that site's |
| Gather routes, feeds, plugin API and owned vocabulary routes (`routes::live`) | one router of the shipped gathers, and one per site that has gathers of its own; rebuilt on a gather change (part 5) |
| Redirect cache, navigation menu cache | per site (part 3) |
| User cache, locale strings | network wide (accounts and translations are the network's) |
| Content type registry, text formats | the network's types and formats, plus each site's own on its host |
| Theme stylesheet cache | per site (themes part 3) |
| Redis plugin cache (`plugin:...`) | per site on a site, today's key on the network |
| Redis cache generations (`cache:gen`) | network wide: a write clears a kind for every site |
| Redis sessions, rate limits, login lockout, OAuth codes, batches, mail webhook tokens, cron lock | network wide (accounts and abuse limits are the network's), plus each site's own request and write budget (`rate:site:<site>`, `rate:site_writes:<site>`) |
| Redirect cache, exact alias cache | one cap each for the install, of which a site holds at most a fifth; the network host and a single site may use all of it |
| Gather routers | one per site that has gathers of its own; a save rebuilds that site's router only |
| Search settings | network wide (the network's settings apply to every site) |
| AI query expansion cache | per site, keyed `(query, site name, slogan, site)` on a site (part 6) |
| Search results, totals and pagers (`search::SearchService`) | per site (part 6) |
| Item embeddings and similarity search (`item_embeddings`) | per site (part 6) |
| Search statistics (`search_query_daily`, `search_daily`) | per site; the main site's are its own (part 6) |
| AI assistant conversations (`ai_conversation`) | per site (part 6) |
| AI providers, keys, budgets, chat, assistant, profile and switch; `ai_usage_log` | per site, no fallback to the network (B607) |
| Static search index (Pagefind bundle) | off in `host` mode: not built, not served (part 6) |
| Plugin `variables` | per site, falling back to the network's value |
| Plugin `cache-api` | per site |
| Plugin `db` tables | structured calls filtered and stamped by the site on a site's host over the kernel's per site tables and every table a plugin declares in `site_tables` (BG54a); raw SQL naming them refused there, except the four trigger stamped plugin tables |
| Plugin `queue` jobs and kernel embed jobs (`plugin_queue`) | per site: the enqueuing site, `NULL` for network wide |
| Dead-letter queue endpoints (`/api/v1/queue/dlq`) | per site on a site's host; every job on `NETWORK_HOST` |
| Plugin `timer` timers (`scheduled_timer`) | per site (`tenant_id`, `NULL` network wide); a timer fires under its site's scope; a name is still unique per plugin install wide, so a second site setting a name another holds is refused |
| `tap_cron` | per site in `host` mode: each site's plugins run on its scope, each site inside a 30 second budget per tick |
| The kernel's own cron tasks | network wide |
| Mail outbox (`mail_outbox`) | per site (its own `tenant_id`) |
| Search index queue (`search_index_queue`) | network wide; emptied by cron in `host` mode, where the static index is off |
| Group types (`group_type`) | network types (`tenant_id` NULL) seen by every site, and each site's own (part 7) |
| Group memberships and grouped items (`group_relationship`), counts (`group_stats`), individual roles | per site, the group's site (part 7) |
| Group grants cache (Redis `group:grants:...`) | per site on a site (`group:grants:site:{site}:...`), today's keys on the network; the user epoch stays per user and is replaced by a change on any site (part 7) |

### Background work takes turns

In `host` mode the plugin queue, plugin timers, mail, text messages and imports
are claimed in turns across sites, so a site that queues thousands of jobs delays
only itself. A claim takes at most `QUEUE_SITE_CONCURRENCY_CAP` rows of one site
while another site has ready rows (default `2`, at least `1`; the queue's own
ceiling is 4 workers per queue). When one site has all the work it uses every
worker slot. Set the variable in the server's environment and restart. The
turn is kept in the database (`background_turn`), so every server shares it.
Details and measured numbers: [Background fairness](../design/hosted-tenancy.md#background-fairness).

### A request budget per site

In `host` mode every request a site's own host answers (static files and
health probes aside) counts in the site's request budget, and every write
(any method but `GET`, `HEAD` and `OPTIONS`) in its write budget too, beside
the per address and per account limits every request already has. A site over
either gets `429 Too Many Requests` with `Retry-After` on its own host; every
other site, and the network host, is served as before. The counts are in
Redis, so they hold across servers, and they cost no extra Redis round trip.
The network host and a single site have no site budget.

The defaults are 30,000 requests and 1,200 writes a minute per site, set so
a busy real site never meets them and a flood does. Change them for every
site with `TROVATO_RATE_LIMIT_SITE` and `TROVATO_RATE_LIMIT_SITE_WRITES` (or
the `rate_limit.site` and `rate_limit.site_writes` settings), read at start.
Give one site its own:

```sh
trovato site limits jibnotes                       # show
trovato site limits jibnotes --requests 60000      # raise one, keep the other
trovato site limits jibnotes --writes 300
trovato site limits jibnotes --clear               # back to the defaults
```

A change reaches every server within a second, with no restart (a server
that missed it picks it up within a minute). A budget is at least 1.

One site cannot crowd another out of the shared caches either, at the default
share: each site, the network host included, holds at most a share of the
redirect cache and of the alias cache, a fifth by default, and a site saving
its gathers rebuilds only its own routes. A share bounds a site rather than
reserving room for the others: a site given a large share can take that much
of a cache, up to all of it at 100, and leaves the rest that much less. Details and the two site measurement:
[Noisy neighbours](../design/hosted-tenancy.md#noisy-neighbours).

### The cache share

The share is a percentage of each cache (10,000 entries each), from 1 to 100.
Set it for every site without its own with `TROVATO_RATE_LIMIT_SITE_CACHE_SHARE`
in the environment (read at start, and it wins), or the
`rate_limit.site_cache_share` setting, which a command stores and every server
applies within a second:

```sh
trovato site limits --default-cache-share 10       # every site: a tenth
trovato site limits jibnotes --cache-share 40      # one site: its own
trovato site limits default --cache-share 30       # the network host
trovato site limits jibnotes --clear               # back to the defaults
```

`default` is the network's own machine name; the network host has a cache
share and no request or write budget. A share is at least one entry and at
most the whole cache; the command refuses 0 and anything above 100. A site
already over a lowered share keeps what it holds and caches nothing new; its
entries leave as they expire (a minute for redirects, five for aliases), so
it comes down to the new share within that time; nothing is evicted early. A single site has no share and keeps the whole of each cache.

### When a site keeps hitting its limit

Every server counts, per site, the requests its request budget refuses, the
writes its write budget refuses, the requests the per address limit refuses on
its host, and the cache entries skipped at its share. Counting costs one
in-memory addition per event; the counts reach Redis once a minute as hourly
totals kept nine days ([multi server](multi-server.md)). An event of a kind
for a site that wrote no warning for it in the 15 minutes before writes one
warning to the log, naming the
site, the kind and its limit:

```text
WARN a site met its limit; further events of this kind in the next 15 minutes are counted, not logged site=0193... machine_name=jibnotes kind=requests limit=30000
```

The rest are counted, not logged, so a flood never floods the log. The
install wide counter `trovato_site_limit_events_total{kind, cache}` on
`/metrics` counts them for every site together.

A network administrator reads the counts per site at
`/admin/network/limits` on `NETWORK_HOST` (linked as *Site limits* in the
Network group), or with `trovato site limits --report` as plain text. Both
list every site that met a limit in the last seven days, most events in the
last 24 hours first, with each kind's count over the hour in progress, the
last 24 hours and the last seven days, the limits the site has now (its own
marked *own*), how full its share of each cache is on the server that drew the
page, and the exact command that changes its limits. A site that met a limit
in at least 20 of the last 24 hours is marked *always triggering*.

What to do with a site on the report:

1. Read which limit it meets. Cache skips alone cost the site its own cache
   misses (an indexed lookup each) and nobody else anything; a site whose
   working set outgrows its share shows a full fill and a steady trickle of
   skips. Refusals cost the site's visitors a `429`.
2. Decide whether the traffic is the site's own. A site whose readers grew
   (steady refusals through the day, many addresses, ordinary pages) has
   outgrown its budget: raise it with the command on its row, for example
   `trovato site limits jibnotes --requests 60000`, or its share with
   `--cache-share`. The change is live within a second.
3. A burst of refusals from few addresses, refusals of the per address limit,
   or requests for many distinct missing paths is abuse, not growth: leave the
   limit where it is (it is doing its job), and block the source at the edge
   or ask the site's owner. A site that is itself the abuse can be disabled
   with `trovato site disable`.
4. Check the report again an hour later: the hour column shows whether the
   change took.

Still shared between sites today (accounts and sessions are each site's own
since BG56): the grants the network's `anonymous user` and `authenticated
user` roles hold that no site role may, the network's text formats (every site reads them), the network's group types, search settings, languages and
translations and the cron cycle itself. The
design ([self contained part plan](../design/hosted-tenancy.md#self-contained-part-plan))
makes every site self contained so it can move to another install; until
those parts land, a site cannot be moved, and do not point real traffic from
several owners at one install in `host` mode, even though resolution itself
refuses an unrecognised host cleanly.

A network administrator (`administer site`) manages sites on `NETWORK_HOST`
at `/admin/network/sites` (create, domains, members, disable and enable,
assigned plugins) and `/admin/network/plugins` (each plugin's policy and the
sites it runs on), or with the `trovato site` and `trovato plugin` commands
below; both go through the same services.

A single-site install needs none of this: leave `TENANT_RESOLUTION_METHOD`
unset and everything below is inert.

## Loading a single site into a hosted site

A single site's config directory (the output of `trovato config export`) and its
content (an import file, `docs/design/import.md`) load into one hosted site, in
this order:

```sh
trovato site create mysite --owner alice --domain mysite.example.com
trovato site plugin enable mysite trovato_categories   # each plugin the site uses
trovato config import ./site/config --site mysite --dry-run
trovato config import ./site/config --site mysite
trovato import ./site/content.ndjson --site mysite
```

The import file may hold the site's accounts (`user` records) ahead of the
items and comments they wrote: an account belongs to one site, so one file
loads a site's content, its authors and its people. `trovato export users
--site mysite` writes them back. `--owner alice` makes a new account `alice`
on `mysite` (add `--owner-mail <address>`); it has no password until
`trovato user reset-password --site mysite alice` sets one.

The site's plugins come first because a config directory does not enable
them: its `plugin_status` files are skipped under `--site`, each with a
warning. So are its roles, languages, lenses, search field
configurations and vote kinds, which are the network's, and any variable
that is not one of a site's own settings, and any row the network holds
exactly as the file says (a built in text format, say), which the site
inherits already.

A site's own settings are its name (`site_name`), slogan (`site_slogan`),
email address (`site_mail`, where replies to its mail go), front page
(`site_front_page`), `llms.txt` text (`llms_txt`), theme choice and theme
settings, and the
`plugin.<plugin>.<key>` variables of every plugin the site runs: so its
pages carry its own name and slogan, its `/` serves its own front page, and
its plugins read their own settings (a field access plugin's field rules,
say). Enable the site's plugins before the import, or their variables are
skipped too, each with a warning naming the plugin. Every other setting
(registration, cron, AI and the rest) stays the network's and is skipped
with a warning. A file whose id the network holds stops
the import with nothing written. A category, a gather and a tile's machine name are
the site's own whatever other sites have, but for the category `stages`, which is
skipped with a warning when the file changes it. A stage comes in as the site's own: the
one that has the file's name there, or a new one ("A site's stages"). A gather with a feed path another
gather of the site has stops the import, naming both. A route is not compared: two
gathers of a site with one route are both stored, and one of them answers there.
A tag file whose slug another tag of the site's category has stops the import too,
naming the file and the slug, and `--dry-run` says so.

One directory loads into several sites as independent copies. An item,
file, alias, menu link, tag or tile whose UUID another site holds is stored
under a new UUID (a v5 UUID of the target site's id and the old one, the same
on every run), and every reference in the directory to it is rewritten to
match: alias sources, menu link paths and parents, the front page, item
fields, tag parents, translations, tile and gather settings. `--dry-run` and
the summary print how many ids were remapped for each type. Importing the
same directory into the same site again changes nothing, and so does
importing the site's own export. `trovato import` does not remap: it keeps
refusing ids another site holds.

`trovato config export ./out --site mysite` writes that site's own
configuration only, and importing it into the same site again reports every
entity `unchanged`. Neither command, with or without `--site`, changes
anything for a single site install.

## Hosting a site on the network

A site that runs today as its own install, from its own repository, moves onto a
hosted network as one site. `deploy/hosted/` holds what that takes; trovato.rs (`jeremyandrews/trovato-site`) is the worked
example, and `deploy/hosted/studio/` the reference install it was proven on.

**The external catalogue.** The kernel image ships only the plugins in this
repository. A site's own plugin, when it has one, is listed in
`deploy/hosted/catalogue.toml` (empty now: trovato.rs is a stock site, all
config and in tree plugins): its name, git URL, full commit SHA and cargo
package.
`deploy/hosted/build-catalogue.sh <out_dir>` clones each entry at its SHA,
builds it with that repository's own `rust-toolchain.toml`, and writes
`<out_dir>/<name>/` with the manifest, the module and any `migrations/`, the
shape the image gives its own plugins. The install appends `<out_dir>` to
`PLUGINS_DIR` (`deploy/hosted/hosted.env.example`). A plugin from there needs a
name of its own: one that starts with `trovato_` or `test_`, or that a plugin of
the image has, is refused unless `PLUGIN_OVERRIDES` lists it
([plugin names](../plugin-development.md#plugin-names)), and **Plugins** in the
admin and `trovato plugin check` say why.

- To add a plugin, add a `[[plugin]]` table and run the script.
- To move a pin, change `rev` to the new full SHA, run the script, then restart.
  Before the restart that first loads a new plugin, install it and make it
  `operator_assigned` (`trovato plugin install`, `trovato plugin policy`), so it
  never runs on another site.
- The script refuses, naming the plugin, a SHA that is not 40 hex characters,
  an `api_version` the kernel would not load (another major, or a newer
  minor), and a manifest without `default_enabled = false`: serve installs a
  newly found plugin enabled by default before any policy is set, which would
  put it on every site. A plugin that passes can still fail to load (a tap it
  lists that the kernel no longer has): `trovato plugin list` prints why.
- A plugin's directory is replaced only once its new build is complete, so a
  failed build leaves the previous one in place.

**The order of commands.** `deploy/hosted/sites/trovato-rs/setup.sh
<site checkout> <owner>` runs them, and a rerun changes nothing:

```sh
trovato site create trovato-rs --owner operator --domain trovato.rs
trovato site domain add trovato-rs www.trovato.rs
trovato site domain primary trovato-rs trovato.rs
trovato plugin policy trovato_contact operator_assigned  # each plugin the network does not run
trovato plugin enable trovato_contact
trovato site plugin enable trovato-rs trovato_contact    # each plugin the site uses
trovato site role add trovato-rs anonymous --permission "access site-wide contact form"
trovato config import <stage>/network               # only the languages the network lacks
trovato config import <stage>/site --site trovato-rs
trovato config import <stage>/site/docs --site trovato-rs
trovato theme offer trovato_rs trovato-rs                # its own theme, for this site alone
trovato theme set trovato.rs trovato_rs
trovato site static import trovato-rs <stage>/static
```

then one restart, so the server loads the newly enabled plugins and the
imported gathers and menus. A plugin the site needs that the network does not
run is made `operator_assigned` before it is enabled, so it runs on that site
alone; one the network runs keeps its policy. If storing the policy fails, the
plugin is disabled again. The script refuses a checkout that is not at the SHA
it pins (`PINNED_REV`), or whose config or static files have changed, and a site of the same
name that the owner given does not own.

The config files left out or renamed some definitions when the network's could not
be changed on a site: an item type of the network's name is left out, and a gather is
loaded under a name of the site's own. A site may now have its own of both. What a standalone site gets from its
installer or a plugin's migration, and so has no config file for (its name and
slogan, an alias), is in `config/` beside the script.
`deploy/hosted/sites/trovato-rs/STATUS.md` lists, row by row, what the site
still does differently from the standalone site, so each kernel release can be
checked against it.

The network's languages are shared by every site, so the script leaves each one
the network has exactly as it is, its place in the order included, and adds one
it lacks after them.

**Templates stay out; static files are the site's own.** `TEMPLATES_DIR` and
`STATIC_DIR` are install wide: adding a site's directories would restyle, and
serve files on, every site. A moved site renders in the stock look until it has
a theme of its own, a child of a project base theme, as trovato.rs has in
`themes/trovato_rs`. The images and documents
its content links to under `/static/` are imported instead with
[`trovato site static import`](../cli-reference.md#trovato-site-static): they are
kept in the file store under the site's prefix and answer on the site's own
addresses only, after the install's `STATIC_DIR`, whose file wins a path both
have. Stylesheets, scripts and fonts are refused; they belong to a theme.
Deleting a site removes its static files.

### A site's files

Every file a site writes is kept in the file store under the site's prefix, its
id in simple form (`{UPLOADS_DIR}/{site}/...`, or `{S3_PREFIX}/{site}/...` in a
bucket), so moving a site copies one prefix. Uploads have always been there.
An import's `file` record is too: copy the site's files to
`{site}/{path}` before `trovato import --site`, where `path` is the record's
own. The file is stored as `local://{site}/{path}` and still served at
`/files/{path}`, the address the imported content names, on that site's
addresses only, so two sites may each serve `/files/kt/logo.png`. Image
derivatives of a site's files are made under `{site}/styles/`. `trovato config
export --site` writes each file's storage URI and address, and `config import
--site` keeps them for a file it creates, under the importing site's prefix.

**Upgrading.** Files already stored outside their site's prefix (files a
site's import placed before this release, like `kt/...`) stay where they are
and keep answering at their address on their own site. A later release adds
`trovato files relocate --site` to move them. Derivatives made before are not
moved; each is made again at its new place the next time it is asked for.

## Settings

| Setting | What it does |
|---|---|
| `TENANT_RESOLUTION_METHOD` | `host` turns on host-based resolution. `header` trusts an `X-Tenant-ID` request header and is only for a proxy that sets it itself and strips it from clients (see below). Unset, or any other value, is the single-tenant default. |
| `BASE_DOMAIN` | The domain sites are created under, e.g. `trovato.site`. A new site's primary domain is `{machine_name}.{BASE_DOMAIN}`. |
| `NETWORK_HOST` | The one hostname that always serves the default tenant: network administration, signup, incoming webhooks. Exempt from the `tenant_domain` lookup entirely. |
| `DOMAIN_CHECK_SECRET` | Bearer token for `GET /_tenant/domain-allowed` (below) from anywhere. With or without it, a loopback caller that sends no forwarding header is answered too, the same rule `/metrics` uses. |
| `TRUSTED_PROXIES` | Must name the reverse proxy's address. Unset, every `X-Forwarded-For` is ignored and every request appears to come from the proxy's one IP, which collapses every per-IP rate limit onto one bucket, for every site at once. |
| `SERVE_UNMANAGED_FILES` | Whether `/files/` serves a stored path that has no `file_managed` row (on by default). In `host` mode such a path answers on `NETWORK_HOST` only: a site's own host serves only files registered to that site, and answers `404` for anything else, even under its own prefix. Set it `false` once every file is registered, and no host serves an unregistered path. |

## TLS: two cases

Trovato's kernel never terminates TLS or speaks to a certificate authority,
that stays in a reverse proxy in front of it, the same shape as
[running more than one server](multi-server.md).

### Subdomains of `BASE_DOMAIN`

One wildcard certificate for `*.{BASE_DOMAIN}`, obtained via DNS-01 (for
example `certbot` with your DNS provider's plugin, renewed by cron) and
loaded into the proxy. Every subdomain a site is created under is covered at
once; no on-demand issuance is needed or triggered for these.

### Custom domains

A custom domain (added only by a network administrator, see
`trovato site create --domain`) needs its own certificate, since it is not
covered by the wildcard. Configure the proxy for on-demand issuance (for
example Caddy's `on_demand_tls`) pointed at:

```
GET /_tenant/domain-allowed?domain={hostname}
```

served by the kernel itself, answered purely from its in-memory tenant
directory, no database query per check. It answers `200` only for a
hostname that has an administrator-added `tenant_domain` row *and* is not
itself a subdomain of `BASE_DOMAIN` (already covered by the wildcard, so
never worth an on-demand certificate); every other hostname, including one a
visitor merely points DNS at without a row, gets `404`. This is what stops a
flood of signups from burning your certificate authority's rate limits: a
stranger cannot make the kernel say yes to a hostname nobody administratively
added.

The endpoint answers two callers: a loopback peer that sends no
`X-Forwarded-For`, `Forwarded` or `X-Real-IP` (the proxy asking on its own
behalf, when it shares a host or a pod with the kernel), and anyone sending
`Authorization: Bearer {DOMAIN_CHECK_SECRET}`. The loopback rule holds
whether or not the secret is set, so a proxy on the same host must add
`X-Forwarded-For` to every request it forwards from a visitor; otherwise a
visitor's request for this path arrives looking like the proxy's own, and
setting the secret does not change that. Most proxies add the header by
default; with it, a forwarded visitor needs the secret like any remote
caller. (The worst a stranger learns is which custom domains are routed,
which DNS already tells them; it cannot cause a certificate to be issued.)

Use `TENANT_RESOLUTION_METHOD=host` for a hosted network, never `header`:
`header` trusts an `X-Tenant-ID` header from whoever sends it, and exists
only for a proxy that sets it itself and strips it from clients.

## Site addresses

A site's address is the host of its primary domain (`tenant_domain` with
`is_primary`), which `trovato site create` sets to
`{machine_name}.{BASE_DOMAIN}`. A site with no primary domain uses its first
domain: the oldest, then the first by name. The scheme, and a port when
`SITE_URL` names one, come from `SITE_URL`: with
`SITE_URL=https://network.example` a site whose primary domain is
`jibnotes.trovato.site` links to `https://jibnotes.trovato.site/...`, and
with `SITE_URL=http://localhost:3000` (a development network) to
`http://jibnotes.localhost:3000/...`.

The address comes from the in-memory domain map, the same one resolution
reads, so it costs no query, and it never comes from the request's `Host`
header: a site reached on a custom domain still links to its primary
domain. Make the custom domain primary to link to it instead, on the site's
row of **Network > Sites** or with
`trovato site domain primary <site> <hostname>`; `trovato site domain
remove <site> <hostname>` then removes the old address if it should no
longer answer (the primary itself is never removed).

Every link Trovato mails to a person who acted on a site opens on that site's
primary domain (when the owner's own domain is primary, that domain, never the
network subdomain), and the mail names that site wherever it names one:
account verification, password reset, an administrator's account mail, the
unsubscribe link of a plugin's mail, group invitation and join request links,
and the "my groups" link. The address is read when the mail is sent, from the
in-memory domain map, so a domain made primary while a mail waits in the
queue is the one it carries. An account belongs to one site, so the token in
each link is redeemed on that site's own host, which is the address the link
carries. A site that is disabled while mail waits is mailed the network's
address, which refuses its account tokens as it refuses a visitor on the
site's own host; re-enable the site and request the mail again. A mail sent
with no site (a network wide job) uses `SITE_URL`; the
`trovato user reset-password` command sends no mail.

These stay on `SITE_URL`, the network's address, on every site: the WebAuthn
relying party, and the form action origin kept by `full_html` (a process wide
filter with no site at hand; on a site an absolute form action to the site's
own address is dropped rather than kept, which is the safe side). Passkeys
therefore work on `SITE_URL`'s own host only, and on a site's host that is listed in
`WEBAUTHN_RELATED_ORIGINS` ([changing the domain](../operations/changing-domain.md)): the relying
party's ID is that host and its origin is exactly `SITE_URL`
(`services/webauthn.rs` `build_webauthn`, which allows no subdomains), so a
passkey ceremony started on a site's host, a subdomain of `BASE_DOMAIN` or
a custom domain, fails the origin check unless that host is listed. A user with a passkey signs in on
the network's host (`SITE_URL`, normally `NETWORK_HOST`). A single site,
and `NETWORK_HOST`, use `SITE_URL` exactly as before.

## Creating a site

```sh
trovato site create jibnotes --owner alice
trovato site create acme --owner bob --domain site.acme.example
```

The first creates `jibnotes.{BASE_DOMAIN}`, owned by a new account `alice` that belongs to that site (the network's own `alice`, if there is one, is another account). The
second adds `site.acme.example` as `acme`'s custom domain, after confirming
it is not `BASE_DOMAIN`, a subdomain of it, `NETWORK_HOST`, or a reserved
name (`www`, `localhost`, anything under `.local`). Both serve at once, with
no restart: the command bumps the same cache generation a running server
polls every 250&nbsp;ms.

A network administrator reaches the screens from the admin navigation on the
main site: a Network group (Sites, Plugins per site) in the sidebar, a card
on the dashboard counting the sites, the disabled ones, the domains and the
plugins offered to sites, and the same pages in admin search. They need
`administer site` and exist on the main site only: on a site's own host
and on a single site every address answers the not found page and no list
names them. `trovato site create` does the same from the command line.

A Site's admin shows only the Site's own pages: its content, files, media,
comments, categories, stages, redirects, content types, gathers, menus, tiles, text
formats, theme, URL aliases and patterns, search settings, users and roles,
plugins, mail, audit log and tool invocations. The install's pages (plugins, AI, settings, performance,
languages, webhooks, account recovery, password policy, access
rules, and the log, status, cron, timer and mail reports) live
on the main site: on a Site's own host no list names them and their
addresses answer the not found page, even to an administrator signed in
there.

## Roles and membership

An account is the network's and signs in on every site, but what it may do
on a site depends on the roles it holds there. Site roles are ordinary
Trovato roles (the same roles, permissions and checks a single site uses)
that belong to one site. Every site starts with three:

- `owner`: everything on the site. The role carries the every permission
  setting, so its holders may do whatever a site role can be given: use the
  content types, text formats and plugins the site adds later, and hand any of
  it to another role. It is not a list to keep up: the Permissions page shows
  every box of it ticked and locked, and nothing is taken from it. What is the
  network's stays refused (network only permissions, below), and on another
  site or the main site the role is worth nothing. `trovato site create
  --owner` makes the owner a member holding it. Several people may hold it, and
  only an owner can give it out or edit an account that has it. Sites created before this release
  get the three roles when the release migrates, and their owners hold
  `owner`.
- `author`: create an item of each content type the network has when the site
  is made, edit and delete their own, publish it, and comment. A content type
  added later, by the site or by the network, is created by owners alone until
  one of them ticks `create {type} content` for another role on the Permissions
  page. Untick it there to stop a role creating one type, everywhere at once:
  the forms, the API, the MCP tools and plugins.
- `moderator`: moderate comments.

Every site also has its own `anonymous` and `authenticated` roles,
which nobody is assigned: on the site's host a visitor who is not signed in
holds the first and every signed in account the second, in place of the network's roles of
those names. They start with what the network's roles grant (a site created
later gets what they grant at that moment), so a site behaves like every
other until a grant is taken from one of them. Taking `access content` from
both closes the site's published items to everyone who holds no role
granting it on that site (its members with `owner`, `author` or `moderator`
still read them; nothing changes on any other site). Network only
permissions are never a site role's: the network's two
roles keep granting them on every site. Roles assigned to an account network
wide keep applying on every site. The three AI permissions (`use ai`,
`configure ai`, `view ai usage`) are the exception both ways: only the site's
own roles give them on a site ([AI on a site](#ai-on-a-site)).

A site may add its own roles, and add permissions to any of its roles:

```sh
trovato site role add jibnotes editor --permission "edit any content"
trovato site member add jibnotes carol --role editor
trovato site member add jibnotes dave@example.com --role author --role moderator
trovato site member list jibnotes
trovato site role list jibnotes
trovato site role remove jibnotes editor --permission "edit any content"
trovato site role remove jibnotes editor
```

`role add` and `role remove --permission` print how many grants they changed
(`grants added: <n>`, `grants removed: <n>`), so a setup script run a second
time reports 0. `role list` shows each role of the site with the permissions
it holds, one grant a line (`--json` for a script). `role remove` without a
permission deletes a role the site added; the roles every site has (`owner`,
`author`, `moderator`, `anonymous`, `authenticated`) are never
deleted, only narrowed, and `owner` is not narrowed either. `trovato site item list jibnotes` lists the site's
items a page at a time ([CLI reference](../cli-reference.md)).

A role held on one site grants nothing on another, and a site's own role is
invisible to every other site. No site role ever holds a network only
permission: the main site's item types, gathers and text formats (a site
owner administers the site's own, below), plugins,
access rules, themes and templates, the network's account list, or
an unfiltered text format. Such a permission is refused when given to a site
role and ignored if a row grants it anyway. The network's administrators
(accounts holding the `administrator` role or any role assigned network wide
with `trovato user role-add`) keep their network permissions off a site, and
hold nothing extra on a site's host: a network role with `is_admin` grants
nothing there.

`member add` answers the same whether or not an account of that name or
address exists, and a site's member list shows its own members only. Group
types inside a site map to its roles by name ([groups](../groups.md)).

### Copies of the network's roles

A new site also gets its own copy of each ordinary role of the network: the
roles plugins seed (`category_admin`, `comment_moderator`, `media_admin`,
`redirect_admin` and the others an enabled plugin adds) and the roles an
operator wrote. The copy is the site's own role from then on: changing or
deleting the network's role changes nothing on any site, and the site's owner
changes its copy as they change any role of theirs, which reaches neither the
network nor another site. A copy holds only what a site role may hold of the
network role's permissions; a role left with none (`oauth_admin`, which holds
only `administer oauth clients`) is not copied. The `anonymous`,
`authenticated` and administrator roles are never copied, and a name the site
has already (`owner`, `author`, `moderator`, `system`) keeps the site's own
role. The permissions that spend or show the site's own AI (`use ai`,
`configure ai`, `view ai usage`) or open its stages (`use stages`,
`publish stages`, `administer site stages`) are never copied: only the site's owner
gives them, and `--replace` below leaves those a copy was given. Nobody is
given a copy: the site's owner gives it on the account form, as they give
every role of theirs (and whom they let manage the site's people may give it
when they hold every permission it holds). A copy takes the network role's
label, or its machine name when another role of the site has that label, or
its machine name and a number when that is taken too.

It also gets its own copy of each item type the main site wrote (below, "A
site's item types"), of each gather marked "Copy to new sites" there (below, "A
site's gathers") and of the categories `tags`, `topics` and `stages` (below,
"A site's categories").

A site created before a role existed, or before this release, does not get
it by itself. Give it one:

```sh
trovato site adopt-template jibnotes role comment_moderator
trovato site adopt-template jibnotes role comment_moderator --replace
```

The first prints the permissions the copy holds; run again, it says nothing
changed and leaves the site's role as it is. With `--replace` the site's role
of that name is given the network role's permissions as they are now, and the
command prints what it added and what it took away. The kinds are `role`,
`item_type`, `category` and `gather`; any other kind, an unknown site or an unknown name is refused
and nothing changes. Each copy records what it came from and a hash of
what it held, so a later release can tell a copy from what the site wrote.

### What the code ships

`trovato site catalogue` lists every item type, gather and text format the
kernel and the enabled plugins ship, one a line: owner, kind, id and
`shipped` (stored as the code shipped it), `edited` (changed since, on the
main site) or `missing` (not stored). The catalogue reports an edit and changes
nothing. A start leaves an edited gather or text format as it is; a plugin's
item type has its label, description and declared fields written again from
the plugin at every start, as before. `--json` adds both hashes. The
load testing plugin, `goose`, is not built with the others and ships no
catalogue file, so its item types are not listed.

```sh
trovato site catalogue
```

## A site's own settings

A site's owner changes the site's settings at `/admin/config/site` on the
site's own host ("Site settings" in the admin menu), or an AI agent proposes
the change over MCP with the tools `site_settings_get` and
`site_settings_save`. Both take `administer site settings`, which every site's
`owner` role holds; give it to another role of the site with `trovato site
role add <site> <role> --permission "administer site settings"`. There are five:

- **Name and slogan.** Shown on every page. Until the site has its own it
  shows the network's, and follows it when the network changes it.
- **Email address.** Where replies to the site's mail go (`Reply-To`). The
  From address is the network's `SMTP_FROM_EMAIL` on every site. With none of
  its own, replies go to the network's address.
- **Front page.** A path of the site itself. One that exists only on another
  site or on the main site is refused.
- **`llms.txt` text.** What the site serves at `/llms.txt`; with none it
  answers 404, whatever the network's says.

A change shows at once and reaches no other site. Registration, SMTP, the
session cookie, maintenance mode, the update check, audit handling, items per
page, view counting and `robots.txt` stay the network's, on the main site's
own settings page.

## AI on a site

Each site pays for its own AI. A hosted site has none until its owner adds a
provider with a key, on the site's own host under **Extend, AI providers**
(`/admin/system/ai-providers`). The network's providers, keys and budgets never
serve a site.

**The operator, once, before any site can store a key:**

1. Make a key with `openssl rand -hex 32` and set it as `ENCRYPTION_KEY` in the
   environment of every kernel process, the same on all of them.
2. Back it up apart from the database. Without it the stored keys, and the two
   step sign in secrets, cannot be opened again.
3. Restart. Until then a site's provider form says that its network's operator
   has to set this up.

**The site's owner:**

1. Add a provider: its address, which must be `https`, its models and its key.
   The key is stored encrypted and never shown again but for its last four
   characters. A site cannot name an environment variable: those are the
   server's. A site's new provider serves every operation that has no default
   yet; the defaults form below the list changes that.
2. Choose who may use it, on the site's Permissions page. At first only the
   site's administrators can. Tick `use ai` for a role to let its members spend
   the key, and for `anonymous` to let visitors.
3. Set limits and read what was used under **AI budgets**
   (`/admin/system/ai-budgets`), which counts this site's calls alone.
4. Turn it off, all of it or one feature, under **AI on and off**
   (`/admin/system/ai`).

`TROVATO_AI` and the network's own switch (`trovato ai off`, or the same page on
the network host) still stop AI on every site, and no site can undo that. The AI
gauges in the metrics describe the network's own providers. Removing a site
removes its providers, keys and usage records.

`trovato config export --site` and `import --site` carry a site's AI settings
and never a key: after an import the owner enters the key again.

## A site's own tiles

A site's owner manages what stands in each region of the site's pages at
`/admin/structure/tiles` on the site's own host (**Structure > Tiles**): add a
tile, change it, move it to another region, reorder it by weight, hide it with
the **Active** box, or delete it. An AI agent reads the tiles over MCP with
`tile_list` and `tile_get`, and proposes a change with `tile_create`,
`tile_update` and `tile_delete`. All of it takes `administer site tiles`,
which every site's `owner` role holds; give it to another role of the site
with `trovato site role add <site> <role> --permission "administer site
tiles"`.

- **What can be chosen.** The regions of the site's theme, the text formats
  the person may use, and the gathers, menus and content types the site has.
  The chat type is offered only while visitor chat is allowed. A tile that
  names something no longer offered keeps it, marked, until another is chosen.
- **The machine name** is used once on a site, and never changes. Two sites
  may use the same one.
- **A text format the owner may not use.** A tile the network placed in
  `full_html`, say, can be moved, relabelled, hidden or deleted, and its body,
  format and type stay as they are.
- **A gather** runs as the visitor who sees the page. Placing it in a tile
  shows nobody what they may not see.
- **The theme's own tiles** are placed once. One the owner deletes or hides
  stays that way when the theme is saved again or changed.

A change shows on the next page and reaches no other site. Limits by path and
role, and a gather tile's layout (`spread`, `row`, `offset`), have no field;
one that an import set is kept when the tile is saved.

## A site's own main menu

Every site has a main menu of its own. A new site's holds **Home** and, when
the site runs `trovato_blog`, a link to its posts at `/blog`. A
visitor sees those links and no others: what plugins register is never a hosted
site's main navigation. The menu is made once, with the site: a site given
`trovato_blog` later starts with Home alone, and its owner adds the link.

The site's owner edits it at `/admin/structure/menus` on the site's own host
(**Structure > Menus > Main navigation**): add a link, change it, reorder it by weight,
nest it under another, hide it or delete it. The item form's **Menu settings**
put the page being written in the menu. Both take `administer site menus`,
which every site's `owner` role holds; give it to another role of the site with
`trovato site role add <site> <role> --permission "administer site menus"`. It
opens that site's menus only, and nothing on the main site.

- **Where it is drawn.** A tile called `main_menu` draws the menu in the
  Navigation region, as a bar that folds behind the Menu button on a phone. The owner moves, hides or deletes that tile under
  **Structure > Tiles** like any other. The header does not draw the menu as
  well, and does not take it back when the tile goes.
- **What is seeded is a default.** A link the owner changes or deletes is never
  put back. `trovato config import --site` with links of the `main` menu takes
  the seeded links away and leaves the ones it brings, and a second import
  changes nothing. A tile it brings that shows the `main` menu replaces the
  seeded one; without one the imported menu is drawn in the header, unless the
  owner has moved or hidden the seeded tile.
- **A site that already had a main menu** when the network was upgraded keeps
  it, in the header, as before.
- **The main site** gets the same menu the first time a server of the network
  starts, unless it has one.

### More menus

The owner makes as many menus as they want with **Add menu** on the same page:
a label, a machine name that never changes, and what the menu is for. Then:

1. **Fill it.** Add links to pages of the site, or to an address off it
   (`https://`, `http://` or `mailto:`).
2. **Show it.** Under **Structure > Tiles**, add a tile of the type **Menu**,
   choose the menu and the region. This takes `administer site tiles`.
3. **Offer it on item forms.** On the page of one of the site's own content
   types, tick the menu under **Menus**. Types the network shares keep the
   menus they came with until the site changes the type.

A menu is deleted once it has no link and no tile shows it; until then the page
says what still uses it. The main navigation and footer menus are always there.

## Who did what on your site

A site's owner reads what was changed on the site, by whom and when, on the
site's own host under **Reports**:

- **Audit log** (`/admin/reports/audit`): each change to an item, comment,
  account, role, address, menu, tile and so on, with a filter by words and
  columns that sort.
- **Tool invocations** (`/admin/reports/tools`): what was asked of the site
  through its tools, by an AI agent, the assistant, the API or a form, and how it
  ended, with filters by tool, effect, channel, outcome and user.

Both list this site's rows and no other's, and both take `view site audit
trail`, which every site's `owner` role holds. Give it to another role of the
site under **People > Roles**, or with `trovato site role add <site> <role>
--permission "view site audit trail"`.

- **Network administrator** in place of a name means that the people who run the
  network did it, on the network's own screens or from the command line. Who it
  was is not shown, and neither is an address. Of what they gave a tool the row
  shows ids, numbers and switches, and `[redacted]` for every text.
- **Rows are never changed or removed by anyone on the site.** They go when they
  reach the age the network's operator set, the same for every site. Deleting an
  account takes its name out of its rows here, or, when the operator chose to erase
  them, takes the rows away, whoever's account it was.
- **Older rows.** What was recorded before the network was upgraded to keep a
  trail per site is shown once it is certain which site it was on. The rest stays
  with the operator: ask them.
- **A site that does not run the audit log plugin** has no audit log page. It
  still has the tool invocations.

**The operator** reads every site's rows on the main site, at the same two
addresses, with `view audit log` and `administer site`. There each row names its
site, a filter picks one site, and **No site** in that filter lists the rows whose
site is not known. An older row that is about no item or comment is on the site of the
account that made it, so what a network administrator did to a site before the upgrade
is under the main site. A network administrator's rows show who it was there. The site
log and the security log stay the operator's alone.

## A site's item types

Every site has its own item types. It starts with the ones the kernel and its
plugins ship (the page, the comment, the tag, the media types and so on) and a
copy of each type the main site wrote before the site was made.

- **An owner changes any of them.** The `owner` role holds `administer site
  item types` and uses `/admin/structure/types` on the site's host. The first
  change to a shipped type gives the site a copy of its own, marked "Changed on
  this site" in the list. Nothing another site has changes, and what the main
  site changes reaches no other site.
- **A changed type can be put back.** Its edit page offers **Put back as
  shipped**, and says first which fields go. The site's items stay and keep
  what they hold in those fields. A type the site made itself cannot be put
  back, and is not deleted while it has items.
- **A plugin's update reaches a changed type.** A field a new version of the
  plugin adds appears on the site's copy too, beside the site's changes.
- **The main site's own types are templates.** A new site gets a copy of each.
  A site made before gets one from the operator:

  ```sh
  trovato site adopt-template jibnotes item_type event
  trovato site adopt-template jibnotes item_type event --replace
  ```

  The first changes nothing when the site has a type of that name. The second
  makes the site's type as the template is now, and prints the fields it gained
  and lost; items keep what they hold.
- Two sites may have a type of one machine name with different fields, and a
  type a plugin ships later under that name leaves both as they are.
- `trovato config export --site` writes the types the site has of its own: what
  it wrote and what it changed. `trovato config import --site` gives the site
  what a file says of any type, a shipped one too.

### A site's categories

Every site has its own categories and tags. A machine name such as `topics` names
one on every site that has it, and each is the site's alone.

- **A new site has three**, copied from the main site's as they are then: `tags`,
  `topics` and `stages`, with no tags.
- **The owner changes their own**: name, description, weight and hierarchy, and may
  delete any but `stages`, which holds the site's workflow stages (below). A
  deletion takes the site's tags in it and no other site's.
- **What the main site changes reaches no other site.** To give a site another
  category of the main site, or the main site's names again:

  ```sh
  trovato site adopt-template jibnotes category cuisine
  trovato site adopt-template jibnotes category topics --replace
  ```

  The first copies the category and none of its tags, and changes nothing when the
  site has one of that name. The second takes the main site's name, description,
  hierarchy, weight and tag type, says which of them changed, and keeps the site's
  tags. A tag keeps the type it was made with, so the command stops and changes
  nothing when the tag type would change and the category has tags: delete them
  first. `stages` is not replaced, and a category that belongs to a group is not
  copied.
- **Commands without a site mean the main site's.** `trovato config export` writes
  the main site's content of every kind and names each other site with the command
  that exports it; `trovato config import` leaves a tag of another site as it is, with
  a warning. Give each site its own folder, and import into a site only the folder
  that holds its own files:

  ```sh
  trovato config export config
  trovato config export config-jibnotes --site jibnotes
  ```

  Neither is a backup of the install: that is a copy of the database and the files.
- **Deleting a site** takes its categories along. It is refused, as before, while
  the site has an item, and a tag is one.

### A site's gathers

Every site has its own gathers, the lists its pages, feeds and tiles show. It starts
with the ones the kernel and its plugins ship and a copy of each gather the main site
marked "Copy to new sites".

- **An owner changes any of them.** The `owner` role holds `administer site gathers`
  and uses `/admin/gather` on the site's host. The first change to a shipped gather
  gives the site a copy of its own, marked "Changed on this site" in the list. No other
  site sees the change, and what the main site changes reaches no other site.
- **The site's copy replaces the shipped gather whole** on that site: its page, its
  addresses, its feeds, the tiles that name it and its API answers. An address the copy
  does not have stops answering there.
- **A changed gather can be put back.** Its edit page and the list offer **Put back as
  shipped**. When another gather of the site has taken one of its addresses, the page
  names that gather and changes nothing: give it another address first. A gather the site
  made itself is deleted instead. A shipped one cannot be deleted: change it, or turn its
  plugin off.
- **A plugin's update** changes the shipped gather, so it does not reach a site that
  changed it. Put the gather back to get the plugin's own. A plugin turned off on a site
  hides its gathers there, the changed ones too, and they return with it.
- **Copy to new sites** is a choice on the gather form of the main site. It is on for a
  new gather, and off for a shipped one the main site changes, which a new site then
  starts with as shipped. A gather of the main site reaches no site that exists. Give it
  to one:

  ```sh
  trovato site adopt-template jibnotes gather newest_recipes
  trovato site adopt-template jibnotes gather newest_recipes --replace
  ```

  The first changes nothing when the site has one of that id. The second makes the site's
  as the main site's is now. Either stops and names the other gather when another gather
  of the site has one of its addresses.
- Two sites may have a gather of one id, and each may have any address.
- A gather with `"network_wide": true` lists every site's rows, answers on the main site
  alone and is copied to no site.
- `trovato config export --site` writes the gathers the site has of its own, and
  `trovato config import --site` gives it what the files say, a changed shipped gather
  too.

### A site's stages

Every site has its own stages beside Live, which all of them share. A site's owner makes
them at `/admin/structure/stages` on the site's own address, works in one with the switch
at the top of the admin pages, and reviews, publishes and undoes at
`/admin/content/stages` ([the editor's guide](../publishing-a-stage.md)). None of it
reaches another site, and another site's stage is not found there.

- **A new site has Live alone.** Its new content goes there until the owner makes a
  stage and marks it the default.
- **Who may.** The `owner` role holds `administer site stages` (make, name, order,
  choose the default, delete), `use stages` (read and edit in one) and `publish stages`
  (review, publish, discard, undo). No other role of the site does until the owner gives
  it, and a role of the network gives none of them on a site.
- **Names are the site's.** Two sites may each have a stage `curated`. `live` is taken.
- **From the command line**, `trovato stage --site jibnotes list`, and every other
  `trovato stage` command, works on that site's stages.
- **The editorial workflow** (`workflow.editorial`) is one setting of the main site. On a
  site its transitions apply only between Live and the stages that site got from the
  network when it was upgraded. A stage the site made itself follows none of them, also
  under a name the workflow uses: who may publish there is who holds `publish stages`.
- **Deleting a site** deletes its stages and what is in them.

## A site's own text formats and group types

Every site inherits the network's text formats and group types.
A site may also own some of its own, which only that site sees and uses:

- The `owner` role holds `administer site text
  formats` and `administer site group types`. With them the owner uses
  `/admin/config/formats` and,
  where the `trovato_groups` plugin runs, `/admin/structure/group-types` on
  the site's host to add and edit the site's own definitions. A network
  format or group type shows as not found there and is never
  edited from a site: it is changed on the main site with `administer site`
  (formats: `administer text formats`, group types: `administer group
  types`). A group type the site adds gets the site's own item type.
- A site's format never takes a name the network already uses, and the network
  cannot later create one a site already owns (the install refuses it with a
  name clash; rename the site's first).
- A site's text format can filter to the tags it lists or escape all HTML,
  never leave HTML unfiltered; that kind (`full_html`) is the network's. A
  site role may hold `use <format>` for the site's own format, which the
  network operator grants with `trovato site role add <site> <role>
  --permission "use <format>"`.
- Deleting a site deletes its own types, formats and gathers with it.
- A single site install is unchanged.

## Plugins per site

The plugins installed on the install are the network's catalogue. Only the
operator installs, upgrades and removes plugin code and enables or disables a
plugin for the whole install (`trovato plugin install|enable|disable`, the
network's `/admin/plugins`); no site role reaches any of that. Each catalogue
plugin then has a policy that says how sites get it:

```sh
trovato plugin policy trovato_book site_choice
trovato plugin policy trovato_audit_log network_only
trovato plugin policy jibnotes_site operator_assigned
trovato plugin policy trovato_comments required
```

- `required` (the default, and what every plugin is after the upgrade): on for
  every site, and no site can switch it off. Every site runs exactly what it
  ran before until the operator changes a policy.
- `site_choice`: off on a site until the site enables it. The site's `owner`
  role holds `administer site plugins`, which switches it on that site only
  (the site's own plugin screen, Configuration, Site plugins, at
  `/admin/config/plugins`, lists what the site is offered: each `site_choice`
  plugin with a turn on or off button, each `required` plugin as on and
  locked. Turning one off asks first and says what the site loses: its pages
  and tiles stop, its data stays. The page exists on a site's own host only).
- `network_only`: runs on the main site, the CLI and network wide jobs,
  never on a site's own host, and no site is offered it.
- `operator_assigned`: runs only on the sites the operator enables it for,
  for one site's own plugin (a project's website, say). No site's own roles
  see it, enable it or disable it, not even on a site it runs on. A site that
  enabled the plugin itself while it was `site_choice` loses it when the
  operator makes it `operator_assigned`, until the operator enables it there.

The main site (machine name `default`) is a site like the others for
`site_choice` and `operator_assigned` plugins: they run there only once
enabled for it (`trovato site plugin enable default trovato_book`), and the
main site's admin menus offer only the plugins it runs. A `required` or
`network_only` plugin runs there with no switch.

The operator switches a `site_choice` or `operator_assigned` plugin on one
site with:

```sh
trovato site plugin enable jibnotes trovato_book
trovato site plugin disable jibnotes trovato_book
```

Two plugins may declare the same route shape (`/group/:id` and
`/group/:slug`, say): each serves it on the sites that run it. `enable`
refuses, before writing anything, to put a plugin on a site where another
plugin enabled there already serves one of its route shapes, naming that
plugin and the path, and the screen's assign refuses the same way. Disable
the other plugin on the site first. While a plugin is `required` it runs on
every site, so `enable` refuses a plugin sharing its shapes on every site.
The refusal guards the assignment only: a policy change can still leave two
such plugins running on one site (making one `required`, say). Then the
first by weight, then name, serves the shape there, and a warning naming
both is logged once per site and shape.

A change reaches every server within a poll, with no restart, and queues a
purge of every page the edge cache holds (pages carry no site tag). From the
CLI the purge goes out before the command ends. On a site that
does not run a plugin, the plugin is absent: its routes answer the not found
page, it adds nothing to forms, menus or gathers, none of its taps, cron work
for the site or queued jobs from the site run, and it stores nothing there.
Disabling a plugin on a site keeps what it stored there; enabling it again
finds it. A plugin's migrations still run once per install, since the code is
shared.

A plugin's own table that holds one site's content (`book_page`,
`editing_lock`, `doc_ingest_status`) names its site in
`tenant_id`, taken from the item each row is about, whatever writes the row.
The owning plugin reads and writes those rows by item, so it works on a
site's own host as it did before. Plugin cache entries, variables and jobs
were already per site. Plugin timers stay network wide.

Plugin code a site uploads itself is not supported before 1.0.

## Disabling a site

```sh
trovato site disable jibnotes
trovato site enable jibnotes
```

A disabled site still resolves (it is not a `404`), but answers `503` "not
available" on every path to everyone except its own members, who sign in on
the site's own host (the sign in routes, by password, passkey or an
external provider, and sign out stay reachable, exactly those routes) and read its
content as before; a member whose account is blocked is refused like
anyone else. Its feeds, sitemap, search and API answer `503` too. The
change reaches every server within a poll, with no restart. Enabling the
site restores everything.

## The main site's front page

A hosting network runs on one domain. `NETWORK_HOST` and `BASE_DOMAIN` are
both `trovato.site`: the network answers at the apex, where network
administration stays, and every site lives under it at
`<site>.trovato.site`. The apex serves a front page saying what the network
is and which sites it hosts. The kernel names neither host; the settings do.

The owner also holds `trovato.blog` and may add it later as a second base
domain; nothing in 1.0 uses it.

DNS: point `trovato.site` and `*.trovato.site` at the proxy. Certificates:
the wildcard `*.trovato.site` does not cover `trovato.site` itself, so
request one DNS-01 certificate naming both `trovato.site` and
`*.trovato.site`. `/_tenant/domain-allowed` answers `404` for the apex, as
for any name under `BASE_DOMAIN`, so on-demand issuance never covers it.

The page is a Landing page (`landing_page`, from the page builder plugin)
on the Manuale theme, made of the same blocks and settings any site owner has:

- `deploy/network-site/config/` holds the page (a Hero, two Sections with a
  Card Grid each, and a Call to Action), its alias `/hosting`,
  `site_front_page` set to that alias, the theme choice, Manuale's settings
  with the network's colours as "Your own colours", the footer's contact tile
  and its "Log in" link, and one hidden link in the main menu, which keeps the
  plugins' own links out of the header.
- `deploy/network-site/static/` holds the cards' pictures, served under
  `/static/` on the network's own address only.

Load both, from the repository, once a server of this release has started
(it adds the Landing page type):

```sh
deploy/aws/scripts/load-network.sh <site>
```

Or, where you run `trovato` yourself:

```sh
trovato config import deploy/network-site/config --skip-unchanged
trovato site static import default deploy/network-site/static
```

What a load changes:

- It writes the files above that differ from what the network holds, and
  nothing else. A second load reports `Imported 0 config entities` and
  `0 stored`. Like any import, it still tells the servers to drop their cached
  copies, so the next requests on every site read the database.
- It puts back any of these the admin has edited since: the page, the theme
  choice and settings, the footer's contact line. Change the files, not the
  page in the item editor.
- `site static import` makes the network's own static files match the
  directory exactly, so a file the network had there that the directory lacks
  is removed. Keep every static file of the network's in the directory.
- The script deletes the front page earlier releases shipped (the Basic Page
  `0193a5a0-0b44-7000-8000-000000000001`), which nothing shows any more. By
  hand, delete it with
  `trovato item delete 0193a5a0-0b44-7000-8000-000000000001`.
- It touches no hosted site, and no tile or menu link of the network's that
  is not in the directory. To take a tile off the page (a chat box in the
  sidebar, say), sign in on the network's address, open **Structure > Tiles**,
  find its row (the chat box's type is `chat`), choose **Delete** and confirm.
  To hide a tile and keep it, choose **Edit** instead, untick **Active** and
  save. A menu link is deleted from its menu under **Structure > Menus**.

Before the first load, check the contact address, `hosting@trovato.site`. It
is the one value meant to be changed, and it is in three places: the two
"Request an invite" buttons in
`deploy/network-site/config/item.0193a5a0-0b44-7000-8000-000000000003.yml`
and the footer's `tile.0193a5a0-0b44-7000-8000-000000000004.yml`.

The apex needs no `tenant_domain` row: `NETWORK_HOST` always serves the
main site, the network itself. No site may take `trovato.site`, and
`trovato site domain add default trovato.site` is refused as reserved, and
not needed. Network administration, every site's audit trail and network wide gathers
answer on `trovato.site`, so keep the front page an ordinary item, as
shipped.

`site_front_page` as imported here is the main site's, served on
`NETWORK_HOST`, the apex, only. A hosted site's `/` serves the
site's own `site_front_page` (loaded with `trovato config import --site`),
and with none, the site's own promoted items; it never tries the network's
front page (it did before BG52a).

To feature a site, once its owner has agreed:

1. Take a picture of its home page at 1440 by 900, save it as WebP (under
   300 KB is plenty) and put it in `deploy/network-site/static/sites/`.
2. Add a card to the first Card Grid (`CardGrid-featured-sites`) of the
   page's file, beside the others:

   ```yaml
   - title: Jib notes
     body: Notes on sailing small boats.
     image_url: /static/sites/jib-notes.webp
     image_alt: "The Jib notes home page: a small boat under sail."
     link_url: https://jibnotes.trovato.site
     link_text: Visit Jib notes
   ```

3. Load again, as above.

The grid shows two cards to a row. With an odd number the last one takes a
row of its own, its words beside its picture, so any number looks finished.

The two "Request an invite" buttons mail `hosting@trovato.site`. They are
where a later invite request form at `/invite`, and after 1.0 signup, takes
over: change those two addresses (`ctaUrl` and `buttonUrl`) and nothing else.
