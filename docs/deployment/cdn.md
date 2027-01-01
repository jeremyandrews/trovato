# Behind a CDN (B303)

A Trovato site can sit behind a CDN: anonymous HTML pages say whether they
may be shared and for how long, carry a header listing the cache tags they
were built from, and every write that changes what a visitor sees tells the
CDN which tags to drop, through a purge plugin.

## The settings

Three environment settings, read once at startup:

| Setting | Default | What it does |
|---|---|---|
| `EDGE_CACHE_MAX_AGE` | `0` | Seconds a browser may cache a public page for (`max-age`). |
| `EDGE_CACHE_S_MAXAGE` | `0` | Seconds a shared cache (the CDN) may cache a public page for (`s-maxage`). |
| `EDGE_CACHE_TAG_HEADER` | `Surrogate-Key` | The header name the tags are sent in. |

A value that does not parse as a non-negative integer, a tag header name
that is not a valid HTTP header token (including one that is present but
blank), or a tag header name that would overwrite a header this layer, or
the response it decorates, already sends (`Cache-Control`, `Vary`,
`Content-Length`, `Content-Type`, `Set-Cookie`), refuses to start, naming
the variable, the same way `COOKIE_SECURE` does.

**The public half is off until `EDGE_CACHE_S_MAXAGE` is set above 0.** This
is deliberate: no existing site starts being cached by a CDN on upgrade. The
private half (below) is always on, because it only stops a shared cache from
storing a personal response, which no correct cache should store anyway.

Set the tag header to whatever your CDN's purge API expects:

- `Surrogate-Key` (the default): Fastly, Varnish.
- `Cache-Tag`: Cloudflare.
- `Edge-Cache-Tag`: Akamai.

## Which responses are public, and which are private

A response may be marked `Cache-Control: public, max-age=<EDGE_CACHE_MAX_AGE>,
s-maxage=<EDGE_CACHE_S_MAXAGE>` (plus `Vary: Cookie`, merged with any existing
`Vary`, and the tag header) only when **every one** of these holds:

- `EDGE_CACHE_S_MAXAGE` is set above 0;
- the method is `GET` or `HEAD`;
- the status is 200;
- the `Content-Type` is `text/html`;
- the request carries no session cookie and no `Authorization` header;
- the response sets no cookie;
- the page's language was decided by the URL alone (a language prefix like
  `/fr/...`, or the site's default language when the site has only one
  language), never by the visitor's session or an `Accept-Language` header.

That last rule is the one easy to miss. A CDN that ignores `Vary` for HTML
(Cloudflare does) would otherwise serve whichever visitor's negotiated
language cached first to every other visitor of the same URL. On a site with
more than one language, an **unprefixed** page (`/about`) is negotiated per
visitor and is never marked public; the same page under its language's
prefix (`/fr/about`) is, because that address means the same thing to every
visitor.

Anything that fails one of these, but was a request carrying a session
cookie or an `Authorization` header, was not `GET`/`HEAD`, or set a cookie,
gets `Cache-Control: private, no-store` instead, whatever
`EDGE_CACHE_S_MAXAGE` is set to. This half needs no setting: it is on by
default, because a signed-in page, an API response authenticated by a
bearer token, a form POST and anything that mints a session cookie (the
login page, for an anonymous visitor) must never sit in a shared cache.

Everything else (an anonymous 404, for example) gets no `Cache-Control`
from this layer at all, exactly as before this change. It is never marked
public.

A route that sets its own `Cache-Control` (a feed, a static file, a health
check) is left exactly as it answered; this layer never overwrites it.

### A plugin's own `Cache-Control` (B489, B400h)

A plugin route may set `Cache-Control`. The kernel treats it as a ceiling it
only tightens:

- It reads the directives on an allowlist: `public`, `private`, `no-store`,
  `no-cache`, `max-age=<digits>`, `s-maxage=<digits>`, `must-revalidate`,
  `proxy-revalidate`, `no-transform`, `immutable`,
  `stale-while-revalidate=<digits>` and `stale-if-error=<digits>`, names in any
  case. Anything else, and anything that does not parse (`max-age=6x0`,
  `max-age="60"`, a number past `u64`), is dropped, never passed through.
  `private="Set-Cookie"` and `no-cache="Set-Cookie"` are read as `private` and
  `no-cache` for the whole response, which is stricter. A comma inside a
  quoted value belongs to that value: `x="a, public"` is one unknown member,
  not a `public`. Every value the plugin gave under any casing of the name is
  read.
- A request carrying the session cookie or `Authorization`, a method other
  than `GET` or `HEAD`, or a response that sets a cookie gets exactly
  `private, no-store`, whatever the plugin said.
- Otherwise `no-store` beats `private`, which beats `public`: `public, private`
  becomes `private`, and `public` or `s-maxage` beside `no-store` is dropped.
  Of two `max-age` or `s-maxage` values, the smaller wins. One header goes out,
  its directives in a fixed order.
- A header a shared cache may store (neither `private` nor `no-store`) gains
  `Vary: Cookie`, merged with the plugin's own `Vary`.
- A header in which nothing parses is dropped, and the rules above decide as
  if the plugin had set none.

These rules are proven in Lean over a model of this layer
(`verification/README.md`, "The edge cache headers"), and a differential test
holds the Rust to the model. Theorems 1 to 5 are about responses whose
`Cache-Control` no kernel handler set; a kernel handler's header is theorem 6's.

1. Privacy: a session cookie, `Authorization`, a method other than `GET` or
   `HEAD`, or a response that sets a cookie means `private, no-store`, with no
   `public`, `s-maxage`, `stale-while-revalidate` or `stale-if-error`.
2. Only tighten: the output is at least as strict as the plugin's header, and
   no `max-age` or `s-maxage` is larger than the plugin's.
3. Coherence: at most one `Cache-Control`, which parses back to exactly what
   was written and never pairs `public` with `private`, or `public` or
   `s-maxage` with `no-store`.
4. Preservation: an anonymous, cookie free `GET` or `HEAD` whose plugin header
   is valid and already coherent keeps exactly its directives.
5. Malformed input never appears in the output.
6. A kernel handler's `Cache-Control` is left as it answered, and `Vary` keeps
   every dimension a handler set and gains `Cookie` at most once.

The proofs assume HTTP caches obey RFC 9111 for the directives modeled; the
CDN itself is not modeled.

## The tag vocabulary

Nine kinds of tag, carried in the configured tag header:

- `site`: every response this layer marks public carries it. Menus, tiles,
  aliases, site settings, the theme and the language all render on every
  page, so a write to any of them purges every cached page of the site at once.
- `items`: carried by a response that ran a listing query (a Gather
  listing, the default front page when it is one, or the search page, even
  when it reports no results).
- `profiles`: carried beside `items` by a listing of accounts' profiles, or of
  translations, which may be of one. Blocking an account, or opening it, purges
  this tag, so a sign up leaves every other listing cached.
- `item:<uuid>`: one per item loaded while serving the response (an item
  page, a tile that shows a specific item).
- `user:<uuid>`: one per account whose name or picture the response shows (an
  author's byline, a comment's author, an account page, an account a plugin
  read through `user-api`). Recorded where a name is resolved for a reader
  (`User::shown_name`).
- `plugin:<name>`: one per plugin the response was built by calling into (any
  tap or function call), or from whose tables or variables the kernel read (a
  gather over a plugin's table, a plugin variable). A committed write to the
  plugin's tables, through any `db` host function, or to its variables purges it.
- `search` and `search:<site>`: carried by a page of search results. The index
  is one for every site, so its rebuild purges `search` on every site.
- `lens:<item_type>.<lens>` (`lens:<site>/<item_type>.<lens>` on a site other
  than the main one): carried by a page drawn with that display configuration.
- `/files/<path>`: carried by an uploaded file's own answer and by each image
  derivative made from it, when the answer is public. It is the only tag on
  those answers, and they carry it whatever `EDGE_CACHE_S_MAXAGE`
  is, because a CDN may keep a public file either way.

**Every tag is scoped to its site (B644).** A response of the site whose id is
`<site>` carries each of its tags twice: in the site's form, `<site>/<tag>`
(for example `<site>/item:<uuid>`), and as it is, `<tag>`. A write on
one site purges the site's form, so it reaches that site's pages alone, and a
write whose effect crosses sites (a network setting, a network plugin variable,
a plugin enabled for the whole network, a write made outside any site's scope,
such as the command line) purges the tag as it is, which every site's pages
carry. A single site install is one site: both forms reach all its pages. The
page cache stores and checks the same strings, and the `tap_cache_purge`
payload names the same strings, so the CDN and the page cache never disagree.

The separator between tags follows the configured header's own convention,
not one fixed choice: `Surrogate-Key` (the default) is whitespace separated,
Fastly and Varnish's own convention, because a comma is a legal character
inside one of their keys and joining with one would merge every tag into a
single, unpurgeable key. Any other configured name (`Cache-Tag`,
`Edge-Cache-Tag`, or anything else) is comma separated, Cloudflare and
Akamai's convention.

If the joined header would exceed 8 KiB, the `item:` tags (in both forms) are
dropped and `items`/`site` are kept (and `profiles`, where it was there), whether or not a listing query actually ran: once
the per-item tags are gone, the page's dependency on any one of them can no
longer be named, so it falls back to depending on all of them. Comment
writes purge `items` as well as the commented item's own tag for the same
reason: a page large enough to hit this cap may have already lost its own
`item:<uuid>` tag by the time a comment on it is posted.

## What a write purges

"The site" is the site the write is made on (the request's or the job's), in
the site's form; "every site" is the tag as it is. A write made with no site
(the command line, a network wide job, a single site install) purges every site.

| Write | Tags purged | Test |
|---|---|---|
| Item create, update, delete, revision delete, translation write | `item:<uuid>`, `items`; an update, a delete and a translation write also `site`, because a menu label mirrors its target's title (so while the page cache is on, such an edit evicts every stored page of that site, and of no other) | `page_cache_test`, `page_cache_purge_test::one_sites_edit_leaves_another_sites_pages_stored` |
| Media item unpublished or deleted, or its author's account deleted | also `/files/<path>` of each file the media item holds, which covers the file and all its derivatives | `media_*` tests |
| File uploaded, stored or replaced | `/files/<path>` of the file | `page_purge_coverage_test` |
| File deleted in the admin | `/files/<path>` of the file | |
| Comment create, update, delete | `item:<the commented item's uuid>`, `items` | |
| Account name, display name or picture changed (the account form, the admin form, the API, tools) | `user:<uuid>` on the account's site (every site for an account of the network's own) | `page_cache_purge_test::a_changed_display_name_renders_the_byline_again` |
| Account blocked or opened | also `profiles`, `item:<its profile's uuid>`. A response so large that its `item:` tags were left out of the header, and which refers to that profile, stays until its time is up | |
| Account deleted | everything of the account's site, and `user:<uuid>` | `page_purge_coverage_test` |
| A plugin's table written through any `db` host function (`insert`, `insert-many`, `update`, `upsert`, `delete`, `batch`, `execute-raw`, `store-embedding`) and committed | `plugin:<owner>`, the plugin whose migration creates the table: on the site whose rows it wrote for a table declared per site (`site_tables`) on that site's host, on every site otherwise. A write to a kernel table, or to a table no plugin's migration creates, purges `site`. A write that rolls back purges nothing | `page_cache_purge_test::a_plugin_table_write_renders_its_pages_again`, `a_plugin_write_that_rolls_back_purges_nothing` |
| A plugin variable (`variables` `set`, the plugin settings form, config import) | `plugin:<name>`: the site's own value purges the site, the network's purges every site | `page_cache_purge_test::a_plugin_variable_renders_its_pages_again` |
| A plugin enabled, disabled or uninstalled network wide | everything of every site | `page_purge_coverage_test` |
| A plugin enabled or disabled on one site | everything of that site | `tenant_isolation_test` |
| Tile create, update, delete | `site` | `page_cache_test` |
| Menu link write, URL alias write (an item's form, the alias admin), config import of either | `site` | `page_cache_purge_test::an_alias_write_renders_the_pages_again` |
| Site setting write (`site_config`), the runtime state `main_menu_seeded` and `file_store` included | `site`; a network setting, every site | `page_cache_purge_test::a_runtime_setting_renders_the_pages_again` |
| The runtime state no page shows: `installed`, `update_status`, `update_check`, `queue_runner` | nothing (`KEYS_NO_PAGE_SHOWS`) | |
| Theme choice, language write, redirect write, Gather query definition write, category/term write, text format write, content type write | `site` | |
| A plugin's item type declaration changed at start | everything of every site | |
| A role's permissions changed, a field's permissions revoked | `site` (a site's roles: everything of that site) | |
| A stage's settings changed (it may close to visitors) | everything of every site | |
| Stage publish or undo, from the admin or `trovato stage` | everything of the site (items, aliases and menus all moved onto Live at once) | |
| A search index build | `search` on every site | `page_cache_purge_test::a_search_rebuild_renders_search_pages_again` |
| `trovato item revision-delete`, `trovato aggregates rebuild`, `trovato references rebuild` | what the same write purges, sent before the command exits | `page_cache_purge_test::the_command_line_repairs_render_the_pages_again` |
| Any other command line write that changes site data (`config import`, `locale import`, `plugin enable` and the like) | every stored page (`cache::clear_everywhere`), and the CDN everything when `EDGE_CACHE_S_MAXAGE` is set | |
| Manual purge from the admin | whatever the operator named on the site, or everything of the site (every site from the network's admin) | |

`crates/kernel/tests/page_purge_coverage_test.rs` fails when a file of the
kernel writes a table the public pages are built from and neither purges nor
is on its reviewed list with the reason.

What purges nothing, because no write is behind it, is listed under "Page
cache" below, with how long it may stay.

## The purge path

A write calls `edge_cache::purge(tags)` (or `purge_everything()` for a
stage publish) right after it commits, or `purge_in(scope, tags)` when its
scope is not the site it is made on. This only adds to a process-wide
pending set, in the form the scope names (see "The tag vocabulary"), cheap,
and safe to call from anywhere. A background task
drains the set once a second: if at least one enabled plugin implements the
`tap_cache_purge` tap, it dispatches the tap once with
`{"tags": [...], "all": false}`, the tags in the same scoped form the tag
header carries (`<site>/site` for everything of one site), or
`{"tags": [], "all": true}` when more than 500 tags are pending, or a purge of
everything of every site was recorded. If no
plugin implements the tap, draining a pending set costs nothing beyond the
set insert that recorded it.

`tap_cache_purge` is a notification: a plugin that implements it only
enqueues the payload onto its own plugin queue (`queue_push`/`queue_enqueue`)
and returns. Delivery, retry and backoff are the plugin queue's job:
`tap_queue_worker` does the actual purge, and a transport failure or a
non-2xx answer from the CDN is retried with the queue's usual backoff and
dead-letter handling.

### Invalidation guarantee

A tag a committed write recorded is dispatched to every enabled purge plugin
at least once after that write. If a plugin fails its dispatch (it traps, runs
out of time, or returns an error, such as a queue push that failed), the drain
logs a warning the first time and keeps that batch for that plugin alone; the
next drain, a second later, sends it to that plugin again with whatever is
pending then. A plugin that keeps failing keeps its batch (more than 500 tags
collapse into one "everything" purge, so it stays small), and the other
plugins are neither held up nor sent the same tags again. Once a plugin has
queued a purge, the plugin queue owns delivery to the CDN. A drain runs to the
end on a task of its own, so an admin's manual purge whose browser leaves the
page still sends what it took. A tag written again while a dispatch naming it
is in flight is purged again by a later drain. What is not covered: no purge
plugin enabled (nothing to purge), and a process killed or crashed with tags
pending (the set lives in memory; the CDN then serves those pages until
`s-maxage`, the page cache until `PAGE_CACHE_TTL`). A server that stops
cleanly runs a last drain once it takes no more requests and its background
work has stopped, before it exits (B644), so a clean stop loses no purge; a
kill can lose at most the last second's.

`verification/tla/EdgeCacheDrain.tla` models this (writes, the pending set and
its cap, overlapping drains, plugin failures) and TLC checks that a written tag
is never dropped (`NeverDropped`) and is eventually purged
(`EventuallyPurged`); the design before B405, which dropped a failed dispatch,
fails `NeverDropped`. See [cache invalidation](../design/cache-invalidation.md)
for the in-process caches' side and how the specs are run.

## The two shipped plugins

Both ship disabled (`default_enabled = false`); enable the one for your CDN
from the plugin admin.

### `trovato_cdn_purge_http`

A plain HTTP POST, for anything that accepts one (Varnish behind a small
script, a Fastly purge-by-tag webhook, an internal cache).

Settings, on `/admin/plugins/trovato_cdn_purge_http/settings` once the plugin is enabled:

- `url` (required): where the purge is POSTed. Unset: the purge is dropped
  with a warning in the log, not retried.
- `secret` (optional): sent as `Authorization: Bearer <secret>`.

The POST body is the same JSON the tap received:
`{"tags": ["site", "item:0b6b3b8e-..."], "all": false}` or
`{"tags": [], "all": true}`, with `Content-Type: application/json`.

### `trovato_cdn_purge_cloudflare`

Calls Cloudflare's `purge_cache` API directly.

Settings, on `/admin/plugins/trovato_cdn_purge_cloudflare/settings` once the plugin is enabled:

- `zone_id` (required): the zone to purge.
- `api_token` (required): a token scoped to `Cache Purge` on that zone,
  sent as `Authorization: Bearer <api_token>`. The plugin declares it as a secret: the settings screen never shows the stored
  value, and config export writes `env:TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_CDN_PURGE_CLOUDFLARE_API_TOKEN_VALUE`
  in its place, so the token never sits in a config file.

Named tags become `{"tags": [...]}` requests, chunked at 30 tags each (the
API's own limit); `all: true` becomes one `{"purge_everything": true}`
request. A response whose body is not `{"success": true, ...}` (including a
200 with `"success": false`) is treated as a failure and retried.

## Configuring Cloudflare

1. **Respect origin cache headers.** Cloudflare's default "Browser Cache
   TTL" and page rules can override what the origin sends; set the zone (or
   a page rule for HTML paths) to honor `Cache-Control` from the origin
   rather than a fixed Cloudflare-side TTL.
2. **Cache HTML.** Cloudflare's default cache rules skip `text/html` by
   default; add a cache rule (or a page rule) that caches HTML when
   `Cache-Control` allows it.
3. **Bypass when the session cookie is present.** Even though every
   personal response already answers `private, no-store`, add a cache rule
   that bypasses cache whenever the request carries an `id` cookie
   (`crate::session::SESSION_COOKIE_NAME`): defense in depth against a
   misconfigured rule elsewhere overriding origin headers.
4. **Cache tag header.** Set `EDGE_CACHE_TAG_HEADER=Cache-Tag`, Cloudflare's
   own header name, so `trovato_cdn_purge_cloudflare`'s purges name exactly
   what the edge cached under.
5. **Enable `trovato_cdn_purge_cloudflare`** and set its `zone_id` and
   `api_token` on its settings screen.

## Page cache (B313)

A site with no CDN, or a CDN miss, still renders every anonymous page from
scratch. The page cache stores the HTML of a page this document already calls
shareable (see "Which responses are public", above) in the Redis every server
shares, and serves it to the next anonymous visitor of the same URL without a
database query, a plugin call or a template render. It is on by default
(B644).

| Setting | Default | What it does |
|---|---|---|
| `PAGE_CACHE_TTL` | `300` | Seconds a stored page lives; `0` turns the page cache off; at most `86400`. |

A value that does not parse, or is over `86400`, refuses to start, naming the
variable. The page cache is independent of `EDGE_CACHE_S_MAXAGE`: use either,
both or neither. A hit carries the same `Cache-Control` and tag header a miss
carries, and `X-Trovato-Page-Cache: hit` (a page rendered and offered to the cache by this request: `miss`; a store that a concurrent write, a Redis error, the size limits or the memory ceiling refused still answers `miss`).

**What is cached.** Exactly the responses the CDN rule above marks public: an
anonymous (no session cookie, no `Authorization`) `GET` or `HEAD` answering
200 with `text/html`, no `Set-Cookie`, no `Cache-Control` set by the route, in
a language the URL fixed. That is one rule in one place (`middleware/edge_cache.rs`).
**What never is:** anything for a signed-in or token-bearing visitor, a form
page (it sets a cookie), a feed or API response, an error, a page of a
multilingual site reached without a language prefix, a request with no `Host`
header, a request whose path is over 2048 bytes or query over 1024 bytes, a
response that sends `Vary` (a hit could not send it again; B400s), and a
response whose size is unknown or over 1 MiB. A request with a session
cookie is never served the stored copy, whatever is stored for its URL. A hit
still passes the rate limit, the installation check and maintenance mode.

**The key.** The SHA 256 of the tenant, the scheme (as the trusted proxy gate
resolves it, so `X-Forwarded-Proto` counts only from `TRUSTED_PROXIES`), the
lowercased host, the path and the raw query string, and after it the version
of the stylesheets and scripts the server holds
([themes.md](../design/themes.md), "Asset versioning"), so an upgraded server
does not serve a page stored by the build before it, which links the older
files. Two hosts, `http` and
`https`, and two query strings are four entries. Every key starts `page:v2:`;
an entry of the release before B644 (`page:v1:`) is never read.

**Invalidation.** Not by tag sets: one Redis hash (`page:v2:tags`) maps each
tag, in its site form and as it is, to a version, and an entry remembers the
version of each form of every tag it was built from. A write that records tags
(the table in "What a write purges") adds one to each it names; every page
carrying that tag is a miss at its next request, however many there are, on
the site the write reached and no other. `trovato cache clear` and the admin
"Clear all caches" add one to `site` as it is, which every page of every site
carries. A render that began before a purge of its site, or of every site,
and ended after it is not stored: each site has its purge counter
(`page:v2:purges:<site>`) beside the one of every site (`page:v2:purges:net`),
so one site's purge refuses no other site's store. A hit is two Redis round
trips: the entry with both counters, then the versions.

**Staleness bound.** A write's tags are applied by the purge drain, once a
second on every server that took the write, so a stored page may be served for
up to about one second after the write that changed it (the drain runs once a second, and a drain still busy with a slow purge plugin or a retry after a Redis error delays the next), and never longer than
`PAGE_CACHE_TTL` for anything below. A server that stops cleanly drains once
more before it exits; a killed or crashed one can lose the purges of its last
second, which then wait out `PAGE_CACHE_TTL`.

**Not recorded.** A page built from the clock or from chance, with no write
behind it, stays as it was stored until `PAGE_CACHE_TTL` ends. In what ships:

| Output | Where | Stays for up to |
|---|---|---|
| A date drawn with the `date_relative` look ("3 days ago", "in 2 hours") | `display/format.rs`, `relative`; no shipped lens uses the look | `PAGE_CACHE_TTL` |
| A gather (a listing or a gather tile) filtered by `CurrentTime` or `CurrentDate` ("upcoming events"); an item that passes out of the window is a change with no write | `gather/gather_service.rs`; no shipped gather uses them | `PAGE_CACHE_TTL` |
| An account page's "member for" | `routes/user_profile.rs`, `member_for` | `PAGE_CACHE_TTL` |

No shipped plugin or tile builds a page from the time or at random. Content
that changes on a schedule with a write behind it (a scheduled publish or
unpublish, `trovato_scheduled_publishing`; an item a retention rule expires)
purges like any other write, when its job makes the write. Writes made outside
the kernel (SQL run by hand) purge nothing. One known gap is a CDN's alone: a
media item whose last public use goes away (the item that used it unpublished)
keeps its files at a CDN until `s-maxage`; files are never in the page cache.

**What is proven (B400s, B644).** `verification/Trovato/PageCacheTheorems.lean`
proves, over a Lean model of the key, the lookup, the store and the
invalidation, each split at its Redis calls, for every request, response and
interleaving of lookups, renders, writes, purges, stores and clears over any
number of sites, and a differential test holds the Rust to the model
on a real Redis ([verification/README.md](../../verification/README.md), "The
anonymous page cache"):

1. Never personal: a stored page is served only to a `GET` or `HEAD` with no
   session cookie and no `Authorization`.
2. Never ineligible: a page is stored only when the one shareability rule
   passes, its body is within 1 MiB, and its path and query are within their
   limits.
3. Key separation: requests that differ in tenant, scheme, host (ignoring
   case), path or query string never share an entry.
4. Freshness: once a purge of a tag has been applied, no page stored before it
   that carries the tag is served again: on its site for a site's purge, on
   every site for a purge of every site.
5. No race: a render that began before a purge of its site, or of every site,
   applied before its store is never stored.
6. Clear everything: after `trovato cache clear` (or "Clear all caches"), no
   page stored before it is served again.
7. Hit equals miss: a hit serves the status, content type, language and
   body (none for a `HEAD`) that the store which made its entry was given,
   with the same `Cache-Control`, `Vary` and tag header as the miss that
   stored it.
8. Site isolation: a purge of other sites leaves a site's stored pages as
   fresh as they were, and its purge counter as it was, unless the write was
   recorded as crossing sites.

They assume SHA 256 has no collision between the encodings of two requests
that differ, Redis runs each transaction and command the page cache sends
atomically (other requests may run between a lookup's two calls and between
a store's two), Redis keeps the keys that never expire, no site id contains
`/` and no recorded tag has the form `<site id>/<rest>`, and each write purges
in the scope this document's table gives it.

**Redis memory.** Entries are JSON of up to about 1 MiB each, each living
`PAGE_CACHE_TTL` seconds, and sessions share the same Redis. Every distinct
query string and `Host` an anonymous visitor sends is its own entry until it
expires, so a client could otherwise fill Redis. The page cache never stores
a page while Redis uses 75% of its `maxmemory` or more, or, with no
`maxmemory` (0), 512 MiB or more; or while the figure cannot be read. Each
server reads the figure (`INFO memory`) at most once every 5 seconds, on the
store path, never on a hit. Stored pages are still served at the ceiling. One
warning is logged when storing stops and one when it resumes, and each refused
store counts in the `page_cache_stores_refused` metric. So the rest of Redis,
sessions included, always has a quarter of `maxmemory`: set `maxmemory` (with
`maxmemory-policy noeviction`, or one that spares keys with no time to live,
such as `volatile-lru`, so `page:v2:tags` and the purge counters stay) to the
sessions' need plus what the pages should have, over three quarters. Losing
the version hash is safe: it holds an epoch each entry remembers, so every
stored page then misses. The version hash holds two fields for each distinct
tag changed since it was created (tens of bytes each) and never shrinks; the
purge counters are one number a site. This setting changes no Redis
configuration.

## Out of scope

No in-process page cache, no
`ETag`/`304` handling, no `stale-while-revalidate`. The page cache above has no request coalescing, compression or per route time to live. Purge by path or URL
pattern, and a `trovato cache purge` command, are not provided; the tag
vocabulary above is the whole purge surface. A multilingual site's
unprefixed pages stay uncacheable; turning off `Accept-Language`
negotiation so they could be is a later change. See `docs/BACKLOG.md`
BL-153 for what is still open.

### Static files: validators, lifetimes and gzip (B286)

A `/static/` response for a file that exists carries an `ETag` (a hash of the
file's bytes) and a `Last-Modified` (the file's modification time, left out if
the file system does not give one), and a request whose `If-None-Match` names
the `ETag` gets a `304` with no body.

| Files | `Cache-Control` |
| --- | --- |
| Pagefind's content addressed files (`index/*.pf_index`, `fragment/*.pf_fragment`, `filter/*.pf_filter`, `pagefind.<hash>.pf_meta`) | `public, max-age=86400, immutable` |
| Pagefind's fixed name files (`pagefind.js`, `wasm.<lang>.pagefind`, `pagefind-entry.json`, the UI files) | `no-cache`: revalidated on every use, now a `304` rather than a full download |
| A stylesheet or script asked for with its current version (`?v=…`, as every kernel page links it) | `public, max-age=86400` |
| A stylesheet or script with no version, or another than the server holds | `no-cache`: revalidated on every use, a `304` when nothing changed |
| Every other static file (images, fonts) | `public, max-age=86400` |

The version is a hash of the files' content
([themes.md](../design/themes.md), "Asset versioning"), so the first page
after an upgrade links the new files by new addresses. A cache in front must
keep the query string in its key. When it also keeps pages
(`EDGE_CACHE_S_MAXAGE` over 0), purge everything once every server is
upgraded: a page it stored before links the older files until its time ends.

The lifetime stays one day so removed content does not outlive it in caches.

Text, JavaScript, CSS, JSON and SVG of 32 bytes or more are gzip compressed
when the browser sends `Accept-Encoding: gzip`, on `/static/` only, with
`Vary: Accept-Encoding`. Pagefind's index files and WASM are gzip inside
already and are never compressed again. The `ETag` is strong, except on a
response that may go out gzipped (an eligible type, 32 bytes or more, and a
request that accepts gzip): there it is weak (`W/"..."`), on the `200` and on
the `304` alike, because the tag hashes the file and not the encoded body.
`If-None-Match` is compared weakly, so revalidation still gets its `304`.

A reverse proxy that already compresses can stay in front as is: a response
that already has a `Content-Encoding` is left alone. To have the proxy do the
compressing instead, make it send no `Accept-Encoding` to the kernel for
`/static/` (nginx: `proxy_set_header Accept-Encoding "";` in that location,
with `gzip on;` for the browser side). The kernel has no switch to turn its
own compression off.
