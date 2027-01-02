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
- the page holds no live block (a page builder component a plugin's code
  draws on every view, B651);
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
cookie or an `Authorization` header, was not `GET`/`HEAD`, set a cookie, or
holds a live block,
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
  than `GET` or `HEAD`, or a response that sets a cookie or holds a live
  block gets exactly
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
   `HEAD`, or a response that sets a cookie or holds a live block means
   `private, no-store`, with no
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

Six kinds of tag, carried in the configured tag header:

- `site`: every response this layer marks public carries it. Menus, tiles,
  aliases, site settings, the theme and the language all render on every
  page, so a write to any of them purges every cached page at once.
- `site:<uuid>`: beside `site`, which of the sites of a hosted network the
  response is of (`TENANT_RESOLUTION=host` only). A change that concerns one
  site's pages alone, a gather of its own, purges this tag and leaves every
  other site's pages cached.
- `items`: carried by a response that ran a listing query (a Gather
  listing, the default front page when it is one, or the search page, even
  when it reports no results).
- `profiles`: carried beside `items` by a listing of accounts' profiles, or of
  translations, which may be of one. Blocking an account, or opening it, purges
  this tag, so a sign up leaves every other listing cached.
- `item:<uuid>`: one per item loaded while serving the response (an item
  page, a tile that shows a specific item).
- `/files/<path>`: carried by an uploaded file's own answer and by each image
  derivative made from it, when the answer is public. It is the only tag on
  those answers, and they carry it whatever `EDGE_CACHE_S_MAXAGE`
  is, because a CDN may keep a public file either way.

The separator between tags follows the configured header's own convention,
not one fixed choice: `Surrogate-Key` (the default) is whitespace separated,
Fastly and Varnish's own convention, because a comma is a legal character
inside one of their keys and joining with one would merge every tag into a
single, unpurgeable key. Any other configured name (`Cache-Tag`,
`Edge-Cache-Tag`, or anything else) is comma separated, Cloudflare and
Akamai's convention.

If the joined header would exceed 8 KiB, the `item:` tags are dropped and
`items`/`site` are kept (and `profiles`, where it was there), whether or not a listing query actually ran: once
the per-item tags are gone, the page's dependency on any one of them can no
longer be named, so it falls back to depending on all of them. Comment
writes purge `items` as well as the commented item's own tag for the same
reason: a page large enough to hit this cap may have already lost its own
`item:<uuid>` tag by the time a comment on it is posted.

## What a write purges

| Write | Tags purged |
|---|---|
| Item create, update, delete, revision delete, translation write | `item:<uuid>`, `items`; an update, a delete and a translation write also `site`, because a menu label mirrors its target's title (so while the page cache is on, such an edit evicts every stored page) |
| Media item unpublished or deleted, or its author's account deleted | also `/files/<path>` of each file the media item holds, which covers the file and all its derivatives |
| File deleted in the admin | `/files/<path>` of the file |
| Comment create, update, delete | `item:<the commented item's uuid>`, `items` |
| Account blocked or opened | `profiles`, `item:<its profile's uuid>`. A response so large that its `item:` tags were left out of the header, and which refers to that profile, stays until its time is up |
| Tile create, update, delete | `site` |
| Menu link write, URL alias write, config import of either | `site` |
| Site setting write (`site_config`), except a runtime-state key (`installed`, the update check's own state) or a plugin variable (`plugin.<name>.<key>`) | `site` |
| Theme choice, language write, redirect write, category/term write, text format write, content type write | `site` |
| Gather query definition write | `site`; on a hosted network `site:<uuid>` of the site it is of |
| A role's permissions changed | `site` |
| Stage publish | everything (items, aliases and menus all moved onto Live at once) |
| Manual purge from the admin | whatever the operator named, or everything |

Notably **not** a purge trigger: a plugin variable write (often made from
`tap_cron`, with no visitor watching), and a command-line write (`config
import`, `trovato cache clear`): those wait out `s-maxage`, the same as any
other change a running server cannot see until its caches expire.

## The purge path

A write calls `edge_cache::purge(tags)` (or `purge_everything()` for a
stage publish) right after it commits. This only adds to a process-wide
pending set, cheap, and safe to call from anywhere. A background task
drains the set once a second: if at least one enabled plugin implements the
`tap_cache_purge` tap, it dispatches the tap once with
`{"tags": [...], "all": false}` (or `{"tags": [], "all": true}` when more
than 500 tags are pending, or an `purge_everything` was recorded). If no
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
plugin enabled (nothing to purge), and a process that exits with tags pending
(the set lives in memory; the CDN then serves those pages until `s-maxage`).

`verification/tla/EdgeCacheDrain.tla` models this (writes, the pending set and
its cap, overlapping drains, plugin failures) and TLC checks that a written tag
is never dropped (`NeverDropped`) and is eventually purged
(`EventuallyPurged`); a design that drops a failed dispatch
(`EdgeCacheDrain_before.cfg`) fails `NeverDropped`. See [cache invalidation](../design/cache-invalidation.md)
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
database query, a plugin call or a template render.

| Setting | Default | What it does |
|---|---|---|
| `PAGE_CACHE_TTL` | `0` | Seconds a stored page lives; `0` turns the page cache off; at most `86400`. |

A value that does not parse, or is over `86400`, refuses to start, naming the
variable. The page cache is independent of `EDGE_CACHE_S_MAXAGE`: use either,
both or neither. A hit carries the same `Cache-Control` and tag header a miss
carries, and `X-Trovato-Page-Cache: hit` (a page rendered and offered to the cache by this request: `miss`; a store that a concurrent write, a Redis error or the size limits refused still answers `miss`).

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
`https`, and two query strings are four entries.

**Invalidation.** Not by tag sets: one Redis hash maps each tag to a version,
and an entry remembers the version of every tag it was built from. A write
that records tags (the table in "What a write purges") adds one to each; every
page carrying that tag is a miss at its next request, however many there are.
`trovato cache clear` and the admin "Clear all caches" add one to `site`,
which every page carries. A render that began before a write and ended after
its purge is not stored.

**Staleness bound.** A write's tags are applied by the purge drain, once a
second on every server that took the write, so a stored page may be served for
up to about one second after the write that changed it (the drain runs once a second, and a drain still busy with a slow purge plugin or a retry after a Redis error delays the next), and never longer than
`PAGE_CACHE_TTL` for anything below.

**Not recorded.** A page built from data no write records, for instance a tile
that shows the time or a plugin that picks at random, stays as it was
stored until `PAGE_CACHE_TTL` ends. The same goes for the writes this
document lists as not purging (a user's display name, a plugin variable).

**What is proven (B400s).** `verification/Trovato/PageCacheTheorems.lean`
proves, over a Lean model of the key, the lookup, the store and the
invalidation, each split at its Redis calls, for every request, response and
interleaving of lookups, renders, writes, purges, stores and clears, and a differential test holds the Rust to the model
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
   that carries the tag is served again.
5. No race: a render that began before a purge applied before its store is
   never stored.
6. Clear everything: after `trovato cache clear` (or "Clear all caches"), no
   page stored before it is served again.
7. Hit equals miss: a hit serves the status, content type, language and
   body (none for a `HEAD`) that the store which made its entry was given,
   with the same `Cache-Control`, `Vary` and tag header as the miss that
   stored it.

They assume SHA 256 has no collision between the encodings of two requests
that differ, Redis runs each transaction and command the page cache sends
atomically (other requests may run between a lookup's two calls and between
a store's two), and Redis keeps the two keys that never expire. Theorem 4 is about purges: these writes change what an anonymous
page shows and record none, so a page stays as stored until `PAGE_CACHE_TTL`
ends:

| Write | Where | What stays stale |
|---|---|---|
| A user's display name, profile or status | `services/user.rs`, `update` | author names and profiles on pages |
| A plugin variable (`variables` host interface) or the plugin settings form | `plugin.*` site settings, skipped by `purge_for_key` | whatever the plugin renders from it |
| Enabling, disabling or uninstalling a plugin network wide from the admin | `plugin/lifecycle.rs` | the plugin's tiles, fields and routes on stored pages |
| A plugin's writes to its own tables | `host/db.rs` | whatever the plugin renders from them |
| A URL alias created, changed or deleted from the alias admin (`/admin/structure/aliases`) | `services/url_alias.rs`, `create`, `update` and `delete`; the page cache keys on the address asked for, before the alias resolves (an item's own alias, set from its form, does purge) | the page at the alias's old and new address |
| A file uploaded or stored | `file/service.rs`, `upload` and `store` | pages listing files (an unpublish or delete does purge) |
| The runtime state settings | `installed`, `update_status`, `update_check`, `queue_runner`, `main_menu_seeded`, `file_store` | the update notice and anything read from them |
| `trovato stage publish`, `trovato stage undo` | `main.rs`, `run_stage_command`: the purge is recorded, but no drain runs in that process and the page cache is not cleared | every page the publish changed |
| `trovato item revision-delete` | `main.rs`, `run_item_command`: tags recorded, no drain, no clear | the item's pages |
| `trovato aggregates rebuild` | `main.rs`, `run_aggregates_command` (`aggregate::rebuild_site`): no purge, no clear | the comment counts a listing shows (`item.comment_count`) |
| `trovato references rebuild` | `main.rs`, `run_references_command` (`content::references::rebuild_sites`): no purge, no clear | anything rendered from the reference index |
| `trovato search rebuild` | `main.rs`, `run_search_command`: the cron run that rebuilds the index records no purge | search result pages, until an item write purges `items` |

The other command line writes that change site data (`config import`,
`trovato import`, `locale import`, `plugin enable` and the like) clear the
page cache through `clear_everywhere` but send no CDN purge. The rest (`mail`,
`message`, `export`, `domain check` and the source extraction command) change
nothing a page shows; `queue-runner` writes the runtime state above.

**Redis memory.** Entries are JSON of up to about 1 MiB each, each living
`PAGE_CACHE_TTL` seconds. Sessions share the same Redis: size `maxmemory` for
both, and watch eviction before turning this on for a large site. Every distinct
query string and `Host` an anonymous visitor sends is its own entry until it
expires, so a hostile client can fill the cache; keep `PAGE_CACHE_TTL` short on
an exposed site, and run Redis with `maxmemory-policy noeviction` or one that
spares the `page:v1:tags` and `page:v1:purges` keys. Losing the version hash is safe: it holds an epoch each entry remembers, so every stored page then misses. The version hash holds one field for each distinct item changed since it was created (tens of bytes each) and never shrinks; the purge counter is one number. Neither expires. The hash is only written while `PAGE_CACHE_TTL` is set. This setting changes no
Redis configuration.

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
