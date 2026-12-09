# Trovato design overview

Trovato is a content management system written in Rust. It keeps content in PostgreSQL as JSONB, runs every feature as a sandboxed WebAssembly plugin, and holds no state in the server process, so any number of instances can run behind a load balancer. This page is the entry point to the design records: it says what the parts are and why they are shaped as they are, and it points to the document that goes deeper.

The code is at https://github.com/jeremyandrews/trovato. The kernel enables and plugins implement, so a feature that only its own routes depend on is a plugin and not a kernel service.

## Design principles

These bind every design and every change, by a person or an agent. The
reasoning and the plan that brings the code in line with the first one are in
[everything-is-an-item.md](everything-is-an-item.md).

1. **Everything that is content is an item.** Comments, category tags, form
   submissions and user profiles are item types with fields, revisions,
   access, stages, search indexing and tenancy, with no parallel system.
   Definitions (content types, categories as containers, forms as
   definitions, roles, text formats) are config. Generated runtime state
   (sessions, tokens, logs, queues, caches) is neither. Credentials and
   secrets (password hash, email address, second factor secrets, recovery
   codes, tokens) stay in `users` and its sibling tables and are never copied
   into an item.
2. **Best in class, not a copy of an old system.** For each decision, survey
   how the current releases of the leading systems solve it
   (Drupal 10 and 11, WordPress, Ghost, Wagtail, Strapi, Directus, Payload),
   name the best solution with a source, and choose it unless the design
   records why not.
3. **Every item query is fast at scale.** Design for 100,000,000 items per
   install, one post with 1,000,000 comments, a category with 1,000,000 tags
   and a form with 10,000,000 submissions. Keyset pagination only, maintained
   counts, an index for each hot query. Performance is never a reason to keep
   content out of the item model.
4. **Access applies on every read path:** gathers, search, feeds, sitemaps,
   the JSON API, MCP and the page cache.
5. **Never build or extend something the plan will throw away.**

Until the parts of [everything-is-an-item.md](everything-is-an-item.md) land,
comments, tags and the data kept about a user still live in tables of their
own; build nothing new on those tables.

## The core model

Everything is an item. A blog post, a page and a product listing are items. Each item has an item type, and any type can carry extra fields. Gather is the query engine that lists items by filter, sort and relationship, without writing SQL. Plugins extend the system through taps, which are named points where the kernel calls into them. A site is built from item types, gathers, tiles, categories and plugins, mostly without new code.

## The stack

| Layer | Technology | Role |
|-------|-----------|------|
| HTTP | Axum on Tokio, with Tower middleware | Routing, sessions, security headers, rate limits |
| Database | PostgreSQL through SQLx | Items as JSONB, users, configuration, search vectors |
| Query building | SeaQuery | Parameterized SQL for Gather and the plugin database API |
| Cache and sessions | Redis, with moka in process | Shared cache with tag invalidation, sessions and locks. Plugin job queues are in PostgreSQL |
| Plugins | Wasmtime | Sandboxed modules loaded at run time, one instance per call from a pooling allocator |
| Templates | Tera | Renders the render tree, with theme templates layered over the kernel's |
| Files | Local disk or S3 compatible storage | Chosen by configuration behind one storage trait |
| Identifiers | UUIDv7 | Time ordered primary keys |
| Observability | Gander request telemetry, Prometheus metrics, tracing | Per request spans, `/metrics`, structured logs |

## Design rules

1. The server process holds no persistent state. Everything lives in PostgreSQL or Redis, so instances scale out without session affinity. The default file storage writes to a local directory, so several servers need a shared volume or S3 compatible storage for uploads.
2. Plugins are untrusted. They reach the kernel only through the host interfaces their manifest lists, defined in `crates/wit/kernel.wit`. The structured database API builds the SQL in the kernel. Only a plugin that declares `raw_sql` in its manifest sends SQL text, and the kernel parses it first.
3. Plugins do not return HTML strings. They return structured render elements as JSON. The kernel draws them through Tera templates. A plugin that returns a raw HTML string is trusted to have escaped its own output.
4. The plugin contract (the WIT surface, `trovato-sdk`, the manifest and the error codes) changes only by addition before 1.0. See [Versioning](Versioning.md).

## What the kernel does

- Serves HTTP, sessions and authentication, and resolves menu routes to plugin handlers.
- Loads plugins, checks their manifests and dispatches taps in weight order.
- Stores items, revisions, item types, categories and users, and applies stages so a set of changes can be reviewed and published together.
- Builds the render tree, runs the form alter tap and renders pages and forms.
- Runs cron, queues and timers for plugin work, and serves files from the chosen storage.
- Indexes content for search, using PostgreSQL full text search and a Pagefind export.
- Routes AI requests to configured providers under permissions and budgets.

## Design documents

| Document | Covers |
|----------|--------|
| [Architecture](Architecture.md) | Components, the stack in detail, the database schema |
| [Content model](Design-Content-Model.md) | Items, fields, revisions, stages, categories |
| [Everything is an item](everything-is-an-item.md) | Comments, tags, form submissions and profiles as items; generic field validation; the part plan (design) |
| [Gather query engine](Design-Query-Engine.md) | How Gather builds and runs queries |
| [Plugin and tap system](Design-Plugin-System.md) | Loading, the sandbox, taps, the host boundary |
| [Plugin SDK](Design-Plugin-SDK.md) | The types, macros and host functions a plugin builds against |
| [Render tree, forms and themes](Design-Render-Theme.md) | Render elements, the Form API, theming |
| [Display layer](display.md) | Spreads, lenses and looks: how gathers, items and fields are shown (design) |
| [Web layer](Design-Web-Layer.md) | Routing, middleware, sessions, authentication |
| [Infrastructure](Design-Infrastructure.md) | Files, cron, caching, error handling |
| [Search architecture](search-architecture.md) | Full text search, the Pagefind export, the index pipeline |
| [AI integration](ai-integration.md) | Providers, budgets, the request tap, assistant features |
| [Privacy and consent](privacy-and-consent.md) | Cookies, consent, privacy notices and user rights for a site and a hosted network, from primary legal sources, and the plan that builds them |
| [Versioning](Versioning.md) | One version for everything, the compatibility rule |
| [Terminology](Terminology.md) | The glossary of Trovato's words |

Other design records in this folder cover single topics, such as [themes](themes.md), [stage workflow](stage-workflow.md), [mail queue](mail-queue.md) and [upgrades and probes](upgrades-and-probes.md).

## Roadmap

What is planned for 1.0 and after is in [ROADMAP.md](../../ROADMAP.md).
