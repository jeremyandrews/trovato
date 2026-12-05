# Running many blogs behind one proxy (host-based tenancy)

This is the operator half of [`docs/design/hosted-tenancy.md`](../design/hosted-tenancy.md).
Part 1 of that design is built: resolution, the `tenant_domain` table, and
per-blog settings storage. A blog's own value for a setting (its site name,
say) is stored and read through `SiteConfig::get_resolved_for_tenant`, but
pages still render the network's values until a later part reads the
request's blog when building them.

Part 2 isolates content: in `host` mode a request on one blog's host never
sees, lists, gathers, comments on, tags or edits another blog's items,
revisions, comments, categories or tags, and everything written there is
stored for that blog. Every gather is filtered to the request's blog unless
its definition says `"network_wide": true`, and such a gather answers only on
`NETWORK_HOST`, never on a blog's host. The audit log, publishing a stage
and changing the workflow stages are on `NETWORK_HOST` only. Plugins that
read or write content through their own SQL (the in-tree series navigation
and book listings, say) name no blog, so on a blog's host their queries over
content tables are refused and those features show nothing there until
plugin storage is scoped per blog.

Part 3 isolates the address and asset tables: two blogs may each own the
same URL alias (`/about`), the same redirect source and the same menu link
path, and a request on one blog never resolves, redirects through, lists,
serves or attaches the other's. Aliases, redirects, uploaded files (and the
references from items to them), menu links and tiles are stored with the
writing blog's id. A file of another blog answers `404` by URL, by id and as
an image derivative, exactly as a missing file does, and an item that
names it saves as if it named a file that does not exist: it holds no
reference to it. The redirect lookup cache and the navigation menu cache are
keyed by blog (the redirect cache keeps its one shared 10,000 entry cap).
Existing rows stay on the default blog. The menus plugins declare at startup
(the registry of built in and plugin menu routes) are the network's own and
are not per blog until the startup routers are built.

Part 4 isolates caches, plugin storage and jobs. Every in-process cache
that holds one blog's data answers a blog only its own entries: the
permission cache (keyed by blog and user, so what a user was found to hold
on one blog is never answered on another), the field access, category and
tag, gather alias and distinct value caches, and, from part 3, the redirect
and navigation caches. The item cache keeps one entry per item, which is
globally unique, and answers it only on the item's own blog. A write still
clears a cache kind for every blog at once, as before. A plugin's cache
entries and tags are stored under `plugin:{tenant_id}:{plugin}:...` on a
blog (the network keeps `plugin:{plugin}:...`), and its variables are stored
on the blog that set them, read back from the blog's own value or else the
network's. A queued job remembers the blog it was enqueued from
(`plugin_queue.tenant_id`, and `tenant_id` in an embed job's payload) and
runs on that blog; a job enqueued on `NETWORK_HOST`, from cron or from the
CLI is network wide, as every job was before. During a rolling deploy
(or after rolling back) a server still running the previous release claims
queued jobs without reading their blog and runs them network wide, so let
the queue drain before the last old server stops, or keep `host` mode off
until every server runs this release. Settings revisions
(`config_revision`) carry the blog they belong to and are listed only on
it.

What each cache, Redis key family, plugin storage call and job is:

| Thing | Scope |
|---|---|
| Permission cache (`permissions.rs`) | per blog, keyed `(blog, user)` |
| Item cache (`content/item_service.rs`) | per blog, keyed by item id, served only on the item's blog |
| Field access cache | per blog, keyed `(blog, decision key)` |
| Category and tag list caches | per blog, keyed `(blog, category)` |
| Gather alias and distinct value caches | per blog, keyed `(blog, key)` |
| Gather definitions cache | network wide (definitions are the network's) |
| Redirect cache, navigation menu cache | per blog (part 3) |
| User cache, content type registry, locale strings | network wide (accounts, types and translations are the network's) |
| Theme stylesheet cache | per blog (themes part 3) |
| Redis plugin cache (`plugin:...`) | per blog on a blog, today's key on the network |
| Redis cache generations (`cache:gen`) | network wide: a write clears a kind for every blog |
| Redis sessions, rate limits, login lockout, OAuth codes, batches, mail webhook tokens, cron lock | network wide (accounts and abuse limits are the network's) |
| Search settings and expansion cache | network wide until the search part |
| Plugin `variables` | per blog, falling back to the network's value |
| Plugin `cache-api` | per blog |
| Plugin `db` tables | refused on a blog's host over content tables (part 2) and over `plugin_queue` and `config_revision` |
| Plugin `queue` jobs and kernel embed jobs (`plugin_queue`) | per blog: the enqueuing blog, `NULL` for network wide |
| Dead-letter queue endpoints (`/api/v1/queue/dlq`) | per blog on a blog's host; every job on `NETWORK_HOST` |
| Plugin `timer` timers (`scheduled_timer`) | network wide: unique per plugin and name, not yet per blog |
| `tap_cron` and the kernel's own cron tasks | network wide |
| Mail outbox (`mail_outbox`) | per blog (its own `tenant_id`) |
| Search index queue | network wide until the search part |

Still shared between blogs until later parts land: plugin timers, the cron
cycle itself, imports and the CLI (which write to the default blog); site
address, feeds and the sitemap; search; blog roles; and the admin screen
for blog creation (the CLI is the only way to create a blog today). Do not point real traffic from several
owners at one install in `host` mode until those parts land, even though
resolution itself refuses an unrecognised host cleanly.

A single-site install needs none of this: leave `TENANT_RESOLUTION_METHOD`
unset and everything below is inert.

## Settings

| Setting | What it does |
|---|---|
| `TENANT_RESOLUTION_METHOD` | `host` turns on host-based resolution. `header` trusts an `X-Tenant-ID` request header and is only for a proxy that sets it itself and strips it from clients (see below). Unset, or any other value, is the single-tenant default. |
| `BASE_DOMAIN` | The domain blogs are created under, e.g. `trovato.blog`. A new blog's primary domain is `{machine_name}.{BASE_DOMAIN}`. |
| `NETWORK_HOST` | The one hostname that always serves the default tenant: network administration, signup, incoming webhooks. Exempt from the `tenant_domain` lookup entirely. |
| `DOMAIN_CHECK_SECRET` | Bearer token for `GET /_tenant/domain-allowed` (below) from anywhere. With or without it, a loopback caller that sends no forwarding header is answered too, the same rule `/metrics` uses. |
| `TRUSTED_PROXIES` | Must name the reverse proxy's address. Unset, every `X-Forwarded-For` is ignored and every request appears to come from the proxy's one IP, which collapses every per-IP rate limit onto one bucket, for every blog at once. |

## TLS: two cases

Trovato's kernel never terminates TLS or speaks to a certificate authority,
that stays in a reverse proxy in front of it, the same shape as
[running more than one server](multi-server.md).

### Subdomains of `BASE_DOMAIN`

One wildcard certificate for `*.{BASE_DOMAIN}`, obtained via DNS-01 (for
example `certbot` with your DNS provider's plugin, renewed by cron) and
loaded into the proxy. Every subdomain a blog is created under is covered at
once; no on-demand issuance is needed or triggered for these.

### Custom domains

A custom domain (added only by a network administrator, see
`trovato blog create --domain`) needs its own certificate, since it is not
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

## Creating a blog

```sh
trovato blog create jibnotes --owner alice
trovato blog create acme --owner bob --domain blog.acme.example
```

The first creates `jibnotes.{BASE_DOMAIN}`, owned by the user `alice`. The
second adds `blog.acme.example` as `acme`'s custom domain, after confirming
it is not `BASE_DOMAIN`, a subdomain of it, `NETWORK_HOST`, or a reserved
name (`www`, `localhost`, anything under `.local`). Both serve at once, with
no restart: the command bumps the same cache generation a running server
polls every 250&nbsp;ms.

There is no admin screen for this yet (a follow-up part); `trovato blog
create` is the only way today.
