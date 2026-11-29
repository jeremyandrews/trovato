A single install can now serve several blogs by host name
(`TENANT_RESOLUTION_METHOD=host`): each request's `Host` header is normalised
(lowercase, no port, no trailing dot, IDNA-folded) and looked up in an
in-memory map built from a new `tenant_domain` table, refreshed without a
restart whenever a blog or domain changes. An unrecognised host gets a bare
`404`, never the default tenant. A configured `NETWORK_HOST` (signup, network
administration) and `/health` are exempt from the lookup. Single-site
installs that never set `TENANT_RESOLUTION_METHOD` see no change at all.

`trovato blog create <machine_name> --owner <user> [--domain <host>]` creates
a tenant, its primary domain under `BASE_DOMAIN`, an optional custom domain,
and the owner's membership, live without a restart.

`site_config`'s primary key widens to `(tenant_id, key)`, so a blog can hold
its own value for a key the network already set; `env:`/`literal:` secret
resolution applies only to network (default-tenant) settings, never a blog's
own.

A blog owner's redirect or URL alias can no longer claim `/user`, `/admin`,
`/api`, `/search` and the kernel's other reserved paths — closing a phishing
hole where a redirect source of `/user/login` would have won over the real
login route, since redirect matching runs ahead of route dispatch.

Out of scope for this part, left for a follow-up: content, file and cache
scoping by tenant, per-blog roles, and the admin screen for blog creation
(the CLI is the only way to create a blog today).
