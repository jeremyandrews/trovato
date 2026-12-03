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

Still shared between blogs until later parts land: in-process and Redis
caches other than those two, plugin storage and queued jobs (cron, imports and the CLI
still write to the default blog); site address, feeds and the sitemap;
search; blog roles; and the admin screen for blog creation (the CLI is the
only way to create a blog today). Do not point real traffic from several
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
