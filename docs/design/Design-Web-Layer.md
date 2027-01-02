# Trovato Design: Web Layer & Sessions

The web layer is an Axum router wrapped in a stack of Tower middleware. Axum
is built on Tokio and Tower, so each concern (timing, security headers,
sessions, rate limits, language) is one layer around the routes, and handlers
take typed extractors for what they need. Sessions live in Redis, and the
permission model is roles over named permission strings, with one `is_admin`
role property as the escape hatch: a user holding such a role has every
permission.

---

## The Web Layer (Axum) and Observability

### Application state

Every handler receives `AppState` (`crates/kernel/src/state.rs`). It is a cheap
clone of an `Arc` around one inner struct, built once at startup. It holds:

- the PostgreSQL pool and the Redis client;
- the two tier cache (`CacheLayer`: an in process Moka tier over Redis);
- the plugin runtime, the tap registry and the tap dispatcher;
- the menu registry, built from `tap_menu` at startup;
- the services: items, categories, gather, search, files, forms, tiles, users,
  roles, aliases, redirects, menu links, stages, comments, mail and the AI
  services;
- the `ThemeEngine` ([Design-Render-Theme.md](Design-Render-Theme.md) and
  [themes.md](themes.md)).

The plugin runtime holds compiled WebAssembly modules, which are `Send` and
`Sync`. A request gets its own instance state through the tap dispatcher, so
nothing mutable is shared between requests.

Permissions are not a global map. `PermissionService` (`permissions.rs`) caches
one entry per user in a Moka cache, holding the user's permission set and role
names. The entry lives for `CACHE_TTL_PERMISSIONS` seconds (default: the global
`CACHE_TTL`, 60) and is also invalidated by `RoleService` on every role or
permission change.

### Telemetry: request timing

`track_request_timing` (`middleware/query_profiler.rs`) is the outermost
middleware besides the trace layer, so it measures the whole request. It runs
the request inside a `RequestProfile` (`telemetry/profile.rs`), a set of
counters in a task local scope. Every database statement, cache call, plugin
call, host function call, gather, template render and outgoing HTTP request
the request makes on its own task passes through a small number of choke points that bump
those counters, so no call site wraps itself.

When the request ends the middleware adds a `Server-Timing` header (the counts
go only to whoever `SERVER_TIMING` allows), counts the request into the HTTP
metrics by route template, logs a slow request at WARN or ERROR with its
breakdown, and leaves a `RequestProfileSnapshot` in the response extensions,
which the performance tests read.

Most of the same choke points open spans under the tracing target
`trovato::telemetry` (`telemetry/mod.rs`); a database statement becomes a
span only when it is exported, and an in-process cache lookup is an event on the
enclosing span. While no layer is interested in the target (export off and no
`RUST_LOG` directive naming `trovato::telemetry`) the spans are disabled and cost
an atomic load; `RUST_LOG=trovato::telemetry=trace` logs them, and with `TRACING_EXPORT=otlp` the export layer (`telemetry/export.rs`) sends
them over OTLP. What is traced, how to export it and how to read a trace is in
[docs/tracing.md](../tracing.md); the design is in
[tracing-and-performance-tests.md](tracing-and-performance-tests.md).

### The middleware stack

`main.rs` builds the router and adds layers. The last layer added runs first.
A request passes through, outermost first: the trace layer, request timing,
security headers, CORS, edge cache headers, tenant resolution, the session
layer, the theme scope, the error page renderer, client address resolution,
per IP rate limiting, bearer token and API token authentication, the per user
rate limit, the installation check, the maintenance check, language
negotiation, the required action gate, session tracking, the audit actor
scope, and the redirect check. Then the route runs.

Two orderings matter:

- Error pages render inside the session layer, because the themed page needs
  the viewer's navigation, and outside the other layers, so a rate limit or
  authentication refusal renders the same way as any other error.
- Tenant resolution sits outside the session and everything that reads
  credentials, so a request for an unknown host gets a bare 404 without
  touching a session.

### Routes

There are three kinds of route.

1. **Static routes.** Each module under `routes/` has a `router()` that
   `main.rs` merges: the front page, install, login and account pages, admin,
   items (`/item/{id}`, `/item/add/{type}`, `/item/{id}/edit`,
   `/item/{id}/revisions`, and others), files, search, health probes
   (`/health`, `/health/live`, `/health/ready`), metrics, the JSON API and
   static assets. A unit test fails if a module has a `router()` that nothing
   mounts.
2. **Plugin gated routes.** Routes that belong to an in tree plugin, such as
   categories, comments, translation, image styles, OAuth, the audit log and
   redirects, are always registered. A per plugin `route_layer` checks at
   request time that the plugin is enabled and answers 404 when it is not
   (`routes::gated_plugin_routes`).
3. **Plugin served routes.** A plugin declares a path, a method, a permission
   and a callback in `tap_menu`. When the entry's `handler_type` is `api`, the
   kernel registers an Axum route for it at startup
   (`routes::plugin_api::build_plugin_api_router`). A request is authorized
   against the entry's permission, then dispatched to the owning plugin's
   `tap_page` with the authenticated user. State changing methods need a CSRF
   token, except when an `Authorization: Bearer` API token authenticated the
   request, because a browser never attaches that header by itself. Entries
   that are unusable, such as a missing callback, a relative path or a path
   that collides with another route, are skipped with a warning. A callback on
   an entry whose `handler_type` is not `api` is logged at startup, because the
   kernel never dispatches it.

Gather queries add their own routes the same way, built once from the query
set (`routes::gather_routes`, `routes::feed`).

### Path aliases

Axum matches a route before layers run, so a layer cannot rewrite the path
and change which route matches. The router therefore has a fallback
(`middleware::path_alias_fallback`). A request that matches no route reaches
it. The fallback strips any language prefix, looks the path up in `url_alias`
for the viewer's language and stage, and on a hit forwards the request to the
inner router at the alias's source path, such as `/item/{id}`. Aliases are
looked up in the viewer's stage first, then in Live. A request whose alias is
not the item's canonical one is redirected. System paths (`/admin`, `/api`,
`/static`, `/files`, `/install`, `/user`, `/item`, the health probes and `/`)
skip the lookup.

A gather route with a parameter (`/trips/{year}`) is a real route, so axum
would match it before the fallback ever ran, and `/trips/paris-2026`, an
item's alias, would be the gather for `year = paris-2026`. So before the live
routes see a `GET` or `HEAD`, `routes::live` asks a probe of the same routes,
whose handlers never run, whether a gather route with a parameter would
answer it. If one would, `middleware::path_alias::alias_before_gather_route`
looks the path up with the fallback's stage and language rules and serves an
exact alias's target the way the fallback would. The check runs before
routing, not in a layer on the gather routes, because a routed request
carries the route's parameters and axum adds them to those of the route the
alias is forwarded to. Only an alias in the language the request is read in
or in the site's default language is looked for, so an alias in another
language neither wins nor hides one that may. The session's stage is looked
up first, for a viewer who may read it (the viewer is loaded only when that
stage has an alias at the path), then Live. Both candidates share one entry in a
per server cache, cleared at once on a `url_alias` write here and on the next
generation poll for a write on another server, so a gather route request
costs one cache read, including for a session that names a stage.
A request matches in this order:

1. Kernel routes, and gather routes with no parameter, which are exact paths.
   A kernel path cannot be aliased (`services::reserved_path::is_reserved`),
   so no alias shadows one.
2. An exact URL alias on the viewer's stage (or Live beneath it), in the
   request's language or the default language.
3. Gather routes with parameters.
4. The fallback: an alias matched ignoring case or in another language, an
   item task under an alias, a language prefix stripped, then 404.

### The menu registry

`tap_menu` returns a list of `MenuDefinition` values. `MenuRegistry`
(`menu/registry.rs`) collects them at startup. It is fixed for the life of the
process, so a change to the set of enabled plugins shows at the next start.

A definition has a path pattern (a parameter segment is written `:name`, as in
`/blog/:slug`), a title, a permission (empty means public), a parent path, a
weight, a visibility flag, a method, a handler type (`page`, `api` or `form`),
a callback and a local task flag. The registry keeps every registration for
routing, because `GET /contact` and `POST /contact` share a path. A second
index keeps one definition per path for navigation and page lookup, and
prefers the `GET` one. `match_path` tries patterns with fewer parameters
first. `children_of`, `root_menus_for` and `local_tasks` build the navigation
trees. Which entries a viewer sees is decided by `nav_entry_for`
(see "Menus in the Render Context" in [Design-Render-Theme.md](Design-Render-Theme.md)).

Menu entries are global. They are not stage aware.

### Breadcrumbs

The kernel does not build breadcrumbs from the menu parent chain.
`routes::helpers::breadcrumb_trail` builds them from the page's address: one
crumb per parent path that is a page the viewer may open (an item alias, a
gather page, or a plugin `page` route with no parameters). See "Breadcrumbs"
in [Design-Render-Theme.md](Design-Render-Theme.md). A breadcrumb that follows
an item's categories is content aware, so it belongs in a plugin, not in the
framework.

---

## Sessions and Authentication

### Session architecture

Sessions are stored in Redis through `tower-sessions` and
`tower-sessions-redis-store` (`session.rs`), because they are short lived and
Redis expires them natively. The Redis connection reconnects after a restart
and gives up on a stuck command after a bounded time, so a Redis outage does
not hang requests forever.

The session cookie is named `id`. It is the only cookie the kernel sets: the
CSRF token, the signed in user and the active stage all live inside the
session. Its flags are:

| Flag | Value |
|---|---|
| `HttpOnly` | Always on. |
| `Secure` | On by default. `COOKIE_SECURE=never` turns it off for a plain HTTP LAN or development site, and is refused when `SITE_URL` is `https://`. |
| `SameSite` | `Strict` by default. `COOKIE_SAME_SITE` may relax it to `lax` or `none`. |
| `Max-Age` | None: the cookie ends when the browser closes. With "Remember me" ticked at sign in, 24 hours, renewed on use. |

The server ends a session after 24 hours of inactivity, whatever the browser
keeps.

An operator who relaxes `Secure` or `SameSite` gives up the protection that
setting provides.

### Permission model

One pure function decides whether a principal holds a permission, and every
request path asks it. The rule is the same for everyone, anonymous visitors
included: nothing is allowed unless the site configured it. A principal holds
what its roles grant, intersected with its token's scope when it acts through
a token. Any permission may be granted to the anonymous role, and then the
visitor holds exactly that. Nothing that was not configured (another role, a
plugin's grant of a write, an "own" permission, a default) opens a write for
a visitor with no session.

Two principals bypass the role table, and only two:

- The administrator: a user holding any role with the `is_admin` property
  (the `administrator` role is one; there is no flag on the account). The
  property is cached with the user's other role data, so it costs no query. A
  token without `full` drops it; the administrator then holds what the
  token's scope grants of everything, never more. On a site's host a network
  role with the property grants nothing; a site's own role with it grants the
  site's own permissions and never a network only one.
- The kernel's background principal (cron and queue workers). It holds no
  permission as such; the checks that name it let it through. It is built only
  by `UserContext::background()` and never from a request.

The scope table is `auth_scope::required_scope`, the only copy. The model does
not restate it.

Where it lives:

- The model: `crates/kernel/src/permission_model.rs`. `Principal`,
  `effective_permissions`, `may` and `Principal::allows`. It also holds the
  write classification (`WRITE_PERMISSION_MARKERS`, `is_write_permission`) as
  plain data, which a proof can mirror.
- The callers: `UserContext::can` (through `UserContext::principal`) and
  `PermissionService::user_has_permission` (through `principal_of_user`).
  Checks written as "is administrator, or has the permission" are `can`.
- The tests: the property tests in the model's own `tests` module (a subset
  of the role grants and of the token scope, adding a role removes nothing,
  narrowing a scope adds nothing, anonymous writes come only from the
  anonymous role), and `tests/permission_route_walk_test.rs`, which walks every
  registered route's write methods as an anonymous client and as a read only
  token holder, then grants the anonymous role one write permission at a time.

Item level access (`check_access`) has its own decision and its own agreement
test; it is outside this model, with two limits taken from it: a plugin grant
on a comment never opens past a token narrower than `full`, and the
administrator test it starts with is the model's.

What is not covered: the route walk reads the kernel route sources, so plugin
routes registered from manifests are checked by the gate in `plugin_api`
(a write with no declared permission needs `full`), not by the walk, and the
public endpoint prefixes are excluded from both passes. Comment posting also
requires a signed in user, a restriction on top of the `post comments`
permission, so granting it to the anonymous role alone does not enable
anonymous posting.

### Stage awareness

A user who holds the `use stages` permission can switch the session to a stage
with `POST /admin/stage/switch` (CSRF protected). The id is stored in the
session under `active_stage`, and `GET /admin/stage/current` reads it back. A
stage that does not exist is refused.

The stage comes from the session and not from the URL, so `/item/{id}` shows
the stage version to someone working in the stage and the live version to
everyone else. `routes::helpers::read_stages` is the one decision: a viewer
without `use stages`, or who names a stage that does not exist, reads Live. A
viewer in a stage reads that stage with Live beneath it. Path alias lookup,
search and gathers all use it. The stage model is described in
[stage-workflow.md](stage-workflow.md).

### The user record

The `User` model (`models/user.rs`) maps the `users` table. The fields the web
layer relies on:

| Field | Meaning |
|---|---|
| `id` | UUID. The anonymous visitor is the row with the nil UUID (`ANONYMOUS_USER_ID`). |
| `name` | The account name, used to sign in. |
| `display_name` | The name shown to readers when set. |
| `pass` | The Argon2id hash, never serialized. Empty for an account with no password. |
| `mail`, `timezone`, `language` | Contact and preference fields. |
| `status` | `1` is active. |
| `created`, `access`, `login` | Timestamps. |
| `data` | JSON for plugin and kernel extras. |

There is no magic user id that bypasses permission checks. An administrator is
a user holding a role whose `is_admin` property is true (`roles.is_admin`),
and the first one is created by the installer, which gives the account the
`administrator` role. The site always keeps an active user holding such a
role: a change that would leave none is refused. The anonymous user has its own row, so content authored by a
deleted account can be reattributed to it.

### Authentication

Passwords are hashed with Argon2id at 64 MiB, 3 iterations and 4 lanes. Sign
in loads the user by name and verifies the password. When there is no such user,
the account is blocked or it has no password, the code verifies against a
dummy hash with the same cost, so the response time does not reveal which
names exist. Failed attempts feed an account lockout service. A successful
sign in updates `login` and `access` through `User::touch_login` and
`User::touch_access`.

Besides the password flow the kernel offers WebAuthn passkeys, OAuth sign in
through the `trovato_oauth2` plugin, bearer and API tokens for non browser
clients, and a recovery flow. Their routes live in `routes/auth.rs`,
`routes/webauthn.rs`, `routes/oauth.rs`, `routes/api_token.rs` and
`routes/recovery.rs`.

### Permission system

Three tables (migration `20260212000002_create_roles.sql`) hold the model:

| Table | Columns |
|---|---|
| `roles` | `id` UUID, `name`, `created` |
| `role_permissions` | `role_id`, `permission`; primary key on both |
| `user_roles` | `user_id`, `role_id`; primary key on both |

Two roles are seeded with fixed ids: `anonymous user`
(`00000000-0000-0000-0000-000000000001`) and `authenticated user`
(`00000000-0000-0000-0000-000000000002`). The anonymous user row is assigned
the anonymous role.

`PermissionService::user_has_permission` answers in this order:

1. An administrator (a user holding a role with `is_admin`) has every permission.
2. The anonymous user has only the anonymous role's permissions.
3. Any other user has the permissions of their assigned roles plus those of
   `authenticated user`.

The permission set and the role names are loaded together and cached per user
(see Application state). Permission names are strings. The kernel defines
its own in `models/role.rs` (`KERNEL_PERMISSIONS`), and plugins declare more
through `tap_perm`, stored in `plugin_permission`.

A request's viewer is a `UserContext` built from the loaded user and these
real permissions by one function. Code never builds a context from a literal
permission list. Templates receive a much smaller view of the viewer; see
"The Viewer in the Render Context" in
[Design-Render-Theme.md](Design-Render-Theme.md).

