# Trovato: Architecture

Trovato is a small kernel that owns the things every site needs (content storage, access, queries, rendering, sessions, caching) and a set of WebAssembly plugins that supply features. The kernel is stateless: everything it remembers lives in PostgreSQL or Redis, so any number of servers can run side by side with no session affinity. This page is the map. Each part links to the document that explains it in depth.

## Stack

| Layer | Technology | Used for |
|-------|-----------|----------|
| HTTP | Axum on Tokio, Tower middleware | Routing and the request pipeline |
| Database | PostgreSQL through SQLx | Items, users, configuration, search vectors |
| Query building | SeaQuery | Parameterized SQL for gather queries and most services |
| Shared cache and state | Redis | Sessions, cache values and tags, cron locks, cache generations |
| In-process caches | moka | Copies of rarely changing database data inside one server, cleared through cache generations |
| Plugins | Wasmtime 51 with a pooling allocator | Sandboxed plugin code, one fresh instance per call |
| Templates | Tera | Themes, with suggestion based template lookup |
| Passwords and sign in | Argon2id, WebAuthn | Password hashing and passkeys |
| Files | Local directory or S3 compatible store | Both behind one `FileStorage` trait |
| Mail | lettre over SMTP | Delivery from a durable outbox |
| Observability | tracing, Prometheus, OpenTelemetry export | Logs, `/metrics`, per request profiling |

## Key design rules

1. The kernel holds no state of its own. Anything that must survive a request or be seen by another server is in Postgres or Redis.
2. Plugins are untrusted. A plugin runs in its own Wasmtime store, with a memory limit, an epoch deadline and only the host interfaces its manifest declares ([Design-Plugin-System.md](Design-Plugin-System.md)).
3. Plugins return data, not markup. A tap hands back JSON, including JSON render elements, and the kernel renders it ([Design-Render-Theme.md](Design-Render-Theme.md)).
4. The kernel enables and plugins implement. A feature that only feature routes depend on is a plugin ([CONTRIBUTING.md](../../CONTRIBUTING.md#kernel-minimality)).

## The crates

The workspace is declared in the root `Cargo.toml`.

| Crate | Owns |
|-------|------|
| `crates/kernel` (`trovato-kernel`) | The `trovato` binary and the library behind it: HTTP server, services, plugin runtime, CLI, and the SQL migrations in `crates/kernel/migrations/` |
| `crates/plugin-sdk` (`trovato-sdk`) | What a plugin builds against: types, render elements, host function bindings and error codes ([Design-Plugin-SDK.md](Design-Plugin-SDK.md)) |
| `crates/plugin-sdk-macros` | The `#[plugin_tap]` attribute macro, which generates a tap's WASM export |
| `crates/wit` | `kernel.wit`, the plugin contract: every host function and every tap |
| `crates/search-index` | The native Pagefind 1.3.0 index codec used to build the static search index ([search-architecture.md](search-architecture.md), [incremental-search-index.md](incremental-search-index.md)) |
| `crates/mcp-server` | The `trovato-mcp` binary, which projects the kernel's tool registry over the Model Context Protocol ([tools.md](tools.md)) |
| `crates/kernel-test-common` | The shared integration test fixture, `TestApp` |
| `crates/test-utils` | Test helpers, including the one sanctioned way to touch the process environment |
| `crates/pagefind-harness` | A development tool that checked Pagefind's tokenizer against a full build. The kernel does not depend on it |

The `benchmarks/` directory holds load and query benchmarks that are not part of the shipped system.

### Plugins

Each directory under `plugins/` is one plugin crate, built for `wasm32-wasip1`, with a manifest (`.info.toml`) that declares its taps, permissions and host interfaces. They fall into groups.

| Group | Plugins |
|-------|---------|
| Content features | `trovato_blog`, `trovato_book`, `trovato_series`, `trovato_comments`, `trovato_categories`, `trovato_media`, `trovato_block_editor`, `trovato_page_builder`, `trovato_contact` |
| Search and AI | `trovato_search`, `trovato_ai` ([ai-integration.md](ai-integration.md)) |
| Publishing and delivery | `trovato_scheduled_publishing`, `trovato_redirects`, `trovato_seo`, `trovato_image_styles`, `trovato_webhooks`, `trovato_cdn_purge_http`, `trovato_cdn_purge_cloudflare` |
| Governance and safety | `trovato_audit_log`, `trovato_content_locking`, `trovato_spam`, `trovato_captcha`, `trovato_oauth2` |
| Languages | `trovato_locale`, `trovato_content_translation`, `trovato_config_translation` |
| Reference and example | `trovato_record_ref`, `trovato_field_access_ref`, `trovato_recovery_ref`, `goose` |
| Test fixtures | the `test_*` crates, which exist to drive end to end tests of one host interface or tap each |

## Inside the kernel

The kernel source is organized by responsibility.

| Area (`crates/kernel/src/`) | Responsibility |
|-----------------------------|----------------|
| `main.rs`, `routes/` | The CLI, router assembly, and one module per group of routes. A module exposes `pub fn router()` and the kernel merges it |
| `middleware/` | The request pipeline layers listed below |
| `plugin/` | Manifest parsing, the Wasmtime runtime, limits, migrations, dependencies, permission and admin navigation registries ([Design-Plugin-System.md](Design-Plugin-System.md)) |
| `tap/` | The tap registry, the dispatcher and the per request state handed to plugins |
| `host/` | The host functions plugins call, one module per interface in `kernel.wit` |
| `content/`, `models/`, `services/` | Item and record types, field handling, the item service, text formats, and the services behind users, roles, aliases, menus, tiles, mail, OAuth, WebAuthn, AI providers and more ([Design-Content-Model.md](Design-Content-Model.md)) |
| `gather/` | Gather queries and categories ([Design-Query-Engine.md](Design-Query-Engine.md)) |
| `stage/` | Stages, review and publish ([stage-workflow.md](stage-workflow.md)) |
| `form/` | The Form API with CSRF, multi-step forms and AJAX ([forms-pipeline.md](forms-pipeline.md)) |
| `theme/` | The Tera engine, the render tree consumer, per blog stylesheets ([Design-Render-Theme.md](Design-Render-Theme.md), [themes.md](themes.md)) |
| `menu/` | The menu registry fed by `tap_menu`, and navigation and breadcrumbs ([Design-Web-Layer.md](Design-Web-Layer.md)) |
| `cache/`, `edge_cache/` | The Redis cache with tag invalidation, cache generations, and edge cache headers and tags ([cache-invalidation.md](cache-invalidation.md)) |
| `file/` | Upload validation and the local and S3 storage backends |
| `search/`, `cron/` | Full-text search, analytics, the index queue, and the cron jobs that drain it |
| `access/`, `permissions.rs`, `group/` | Item access decisions, role permissions and groups |
| `config_storage/` | Configuration export and import |
| `batch/`, `import/`, `tools/`, `assistant/` | Batch jobs, bulk import ([import.md](import.md)), the tool registry ([tools.md](tools.md)) and the AI assistant scopes |
| `telemetry/`, `metrics/` | Per request profiling and Prometheus metrics ([tracing-and-performance-tests.md](tracing-and-performance-tests.md)) |

`AppState` in `state.rs` is the handle every route receives. It owns the database pool, the Redis client and one `Arc` of each service.

## How a request flows

### Middleware

`main.rs` builds the inner router by merging every route module, then wraps it in layers. Axum runs the last layer added first, so the list below runs from the outside in.

1. The front page rewrite, so `/` is served as the configured front page path before routing.
2. Trace and request timing (`Server-Timing`), then security headers, then CORS.
3. Edge cache headers, set on the way out so they see the session layer's cookie.
4. Tenant resolution, which picks the blog a request is for and answers an unknown host with a bare 404 before any session loads. In the default mode it does nothing ([hosted-tenancy.md](hosted-tenancy.md)).
5. The Redis backed session layer, then theme scoping (the admin theme under `/admin`, the default theme elsewhere).
6. The error page renderer, which turns marked errors into the themed error page for a browser and the error body for other clients.
7. Client address resolution, then per IP rate limiting, bearer token and API token authentication, and per user rate limiting.
8. The installation check, the maintenance mode check, language negotiation, and the required action gate (for example a forced password change).
9. Session tracking, audit actor scoping, and the redirect check.
10. Route matching.

A request that matches no route reaches a fallback that resolves URL aliases and sends the rewritten path back through the inner router. Alias resolution is a fallback and not a layer because Axum chooses the route before a layer can rewrite the path.

### Routing

Kernel routes are static modules. Plugins add routes only through data. A `tap_menu` entry is gathered into the menu registry at startup, and the kernel registers the route and dispatches it to the plugin callback. Gather queries can declare route aliases and RSS or Atom feeds, and these are registered the same way. A plugin that claims a path the kernel serves stops the boot with a message naming the plugin. The registry and handler are described in [Design-Web-Layer.md](Design-Web-Layer.md).

### Taps

A tap is a named extension point. The tap registry maps each tap name to the plugins that export it, ordered by weight, lowest first. `TapDispatcher::dispatch` calls each handler in turn and collects the JSON each returns. A plugin that traps, times out or errors is logged and skipped, so one bad plugin does not fail the request.

Each call gets a fresh instance from the pooling allocator in its own store, with a memory cap and an epoch deadline. Request taps get a short deadline. Background taps (`tap_install`, `tap_cron`, `tap_queue_worker`, `tap_queue_info`, `tap_timer`) get a longer one. Each call is one span and counts toward the request's profile. Host functions are reachable only when the manifest lists the interface in `host_interfaces`. The full list of taps and host interfaces is in `crates/wit/kernel.wit` and the generated facts in [AGENTS.md](../../AGENTS.md).

### Viewing an item

Showing an item is the clearest path through the whole system.

1. The item route asks the item service to load the item for viewing, in the viewer's stage. The service checks access, which includes `tap_item_access`, and reads the item and its current revision.
2. The service dispatches `tap_item_view`. Each plugin returns JSON render elements for the item.
3. The route renders the item's own fields, then renders each plugin's output through the render tree consumer, which turns elements into HTML through Tera templates. A plugin that returns a raw HTML string is trusted to have escaped it. Text fields go through the text format filters.
4. The theme engine picks a template by suggestion (most specific name first) and wraps the result in the page template with navigation, tiles and the viewer's flash messages.
5. The response layers add edge cache headers and tags, security headers and `Server-Timing`.

### Gathering

A gather query is stored as data in `gather_query`: filters, sorts, relationships, a pager and a display. `GatherService` turns it into SeaQuery SQL, applies item access in the query itself, and caches its definitions and distinct value lists. Result rows are not cached, because they depend on the viewer. Plugins can extend filters, relationships and sorts through `tap_gather_extend`. See [Design-Query-Engine.md](Design-Query-Engine.md).

### Forms

The Form API builds a declarative form, runs `tap_form_alter`, stores multi-step state in `form_state_cache`, checks CSRF with `require_csrf` on every state changing request, and runs `tap_form_validate` and `tap_form_submit`. See [forms-pipeline.md](forms-pipeline.md).

## Background work

Cron is distributed. Each job takes a Redis lock, so across any number of servers it runs once. Cron runs `tap_cron` in plugins, drains the search index queue, and rebuilds the static search index. Plugins also have a durable job queue (`plugin_queue`, worker taps), precise timers (`scheduled_timer`, `tap_timer`) and a durable mail outbox (`mail_outbox`). See [plugin-queue.md](../plugin-queue.md), [plugin-timers.md](../plugin-timers.md) and [mail-queue.md](mail-queue.md).

## Caching

Redis holds the shared cache. A value carries tags, and invalidating a tag removes every value that has it, on every server. A few services keep an in-process copy of rarely changing database data in moka. A write clears its own copy and bumps a counter for that kind of cache in a Redis hash. Every server polls the hash and clears a kind when its counter changes. [cache-invalidation.md](cache-invalidation.md) states the guarantees, and [Design-Infrastructure.md](Design-Infrastructure.md) covers the rest of the infrastructure.

## Search

Search has three layers. PostgreSQL full-text search runs on a `search_vector` column on `item`, kept current by triggers and weighted by `search_field_config`. A native Pagefind index gives instant client side results, built incrementally through `search_index_queue` and the ledger tables. Optional AI features add semantic search with pgvector embeddings and AI summaries. See [search-architecture.md](search-architecture.md), [incremental-search-index.md](incremental-search-index.md) and [ai-integration.md](ai-integration.md).

## The database

Migrations in `crates/kernel/migrations/` run at startup under a lock. Each leaves the previous release working ([upgrades-and-probes.md](upgrades-and-probes.md)). Sessions are not in the database: they are in Redis. The main tables, grouped by purpose, are below.

### Content

| Table | Holds |
|-------|-------|
| `item` | One row per item: type, title, author, status, flags, the JSONB `fields`, and `search_vector` |
| `item_revision` | Every revision of an item |
| `item_type` | The content types and their field definitions |
| `item_field_index` | Index support for fields marked filterable and sortable ([field-indexes.md](field-indexes.md)) |
| `item_counter`, `item_accessibility` | The optional view counter and the stored accessibility finding count |
| `comment` | Comments on items |
| `file_managed`, `file_reference` | Uploaded files and where they are used |
| `url_alias` | Path aliases |
| `menu_link` | Menu links |
| `tile` | Tiles (blocks of content placed on pages) |
| `text_format` | Text formats and the tags each allows |
| `language` | Enabled languages |

### Categories

| Table | Holds |
|-------|-------|
| `category` | A named collection, with a hierarchy setting of flat, single parent or multiple parents |
| `category_tag` | The tags inside a category |
| `category_tag_hierarchy` | Parent links between tags, which allow a DAG |

### Stages

A stage is a `category_tag` row. The older standalone `stage` table was dropped.

| Table | Holds |
|-------|-------|
| `stage_config` | Stage specific fields for a tag: machine name, visibility, default |
| `stage_item_revision` | The revision of an item that a stage holds |
| `stage_published_revision`, `stage_publish` | What publishing moved, and the record of each publish |
| `stage_deletion` | Deletions made in a stage and not yet published |
| `stage_retired_copy_translation` | Translations set aside when stage copies were retired |
| `config_revision`, `config_stage_association` | Configuration changes and the stage they belong to |

See [stage-workflow.md](stage-workflow.md).

### Users and access

| Table | Holds |
|-------|-------|
| `users` | Accounts |
| `roles`, `user_roles`, `role_permissions` | Roles and the permissions they grant |
| `plugin_permission` | Permissions that plugins declare through `tap_perm` |
| `access_rule` | Rules that block sign ups and sign ins by name, email or address |
| `api_tokens` | API tokens |
| `webauthn_credentials` | Passkeys |
| `password_reset_tokens`, `email_verification_tokens` | Single use tokens |
| `recovery_codes`, `recovery_email_challenges` | Account recovery |
| `user_mail_preference`, `user_subscriptions` | Mail opt outs and subscriptions |
| `group_type`, `group_relationship`, `group_membership_role`, `group_stats` | Groups and who belongs to them ([groups.md](../groups.md)) |
| `tenant`, `tenant_domain`, `user_tenant` | Blogs and the hosts and users that belong to them. Content tables carry a `tenant_id` |

### Configuration and plugins

| Table | Holds |
|-------|-------|
| `site_config` | Site settings and plugin variables, which are keyed `plugin.<name>.<key>` |
| `plugin_status` | Which plugins are installed and enabled |
| `plugin_migration` | Which plugin migrations have run |
| `gather_query` | Stored gather queries |
| `form_state_cache` | Multi-step form state |
| `admin_preference` | Per user admin settings |

### Background work and mail

| Table | Holds |
|-------|-------|
| `plugin_queue` | Jobs for plugin queue workers |
| `scheduled_timer` | Precise timers |
| `mail_outbox`, `mail_suppression` | Outgoing mail and addresses that must not be mailed |

### Search and AI

| Table | Holds |
|-------|-------|
| `search_field_config` | Which fields are searchable and their weights |
| `search_index_queue`, `search_index_state`, `search_index_file`, `search_page`, `search_page_terms`, `search_chunk` | The incremental static search index |
| `search_daily`, `search_query_daily` | Search analytics |
| `item_embeddings`, `item_embed_status` | Semantic search vectors (created only when pgvector is installed) and per item embedding state |
| `ai_usage_log`, `ai_conversation`, `ai_proposal` | AI usage and budgets, and assistant chats; `ai_proposal` is kept for one release and no longer written (proposals are in `tool_proposal`) |

### Audit and logs

| Table | Holds |
|-------|-------|
| `security_audit_log` | Security relevant events |
| `system_log` | Warnings, errors and notable events for the site log report |
| `tool_invocation` | One row for each tool call, whatever surface made it |
| `tool_proposal` | The writes waiting for a person to apply them, from every surface ([tools.md](tools.md)) |
