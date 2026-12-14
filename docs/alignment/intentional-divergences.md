# Design Choices

Each section documents one deliberate design choice: what Trovato does, why, and the benefits gained. Cross-references the Decision Log in `docs/design/Design-Project-Meta.md` Section 21.

---

## 1. WASM Sandboxed Plugins

**Trovato approach:** Plugins compile to WASM and run inside Wasmtime with WASI stubs. Filesystem access returns `ENOSYS`. No network access except through the HTTP host interface, which a plugin must list in its manifest. No shared mutable state. Plugin panics are caught as Wasmtime traps -- the kernel continues serving. Plugins communicate with the kernel exclusively through a structured JSON protocol over the WASM boundary.

**Why:** Untrusted third party code is the biggest operational risk of a plugin system. WASM sandboxing eliminates entire classes of vulnerabilities: arbitrary file read/write, unrestricted network access, remote code execution via plugin upload. Outbound requests exist only through the declared HTTP interface, so what a plugin can send out depends on the capabilities granted to it. The performance cost (~5 us instantiation via pooled stores) is negligible.

**Benefits:** Runtime isolation, language flexibility (any WASM-targeting language), safe third-party plugins, no process crashes from plugin bugs.

**Decision Log ref:** "WASM for plugins" -- runtime loading, sandbox, language flexibility. Reversal cost: High.

---

## 2. JSONB Field Storage

**Trovato approach:** All fields for an item are stored in a single `fields` JSONB column on the `item` table. Loading an item is a single-row fetch. Field queries use PostgreSQL JSONB operators (`fields->>'path'`) with expression indexes for performance.

**Why:** One row per item avoids the N+1 JOIN problem of a table per field. Loading an item with 10 fields is one indexed query. PostgreSQL's JSONB indexing (GIN, expression indexes) provides query performance comparable to dedicated columns for most access patterns.

**Benefits:** Single-query item loading, flexible schema (add fields without ALTER TABLE), no migration cost for field changes, simpler codebase.

**Decision Log ref:** "JSONB for field storage" -- eliminates N+1 JOINs, flexible schema. Reversal cost: High (data migration). Benchmarking planned in Section 16.

---

## 3. RenderElement JSON, Not Raw HTML

**Trovato approach:** Plugins normally produce no HTML. They build `RenderElement` JSON trees using the SDK's fluent builder API. The kernel converts these to HTML via Tera templates. Text values pass through `FilterPipeline` based on the declared `#format`. A plugin that returns an HTML body from an API route (`tap_page`) is the exception, and that plugin must escape what it prints.

**Why:** XSS is a common vulnerability class. Render trees pass through the kernel, which escapes text by default, so the usual plugin path does not depend on developer discipline.

**Benefits:** XSS prevention for render trees, alterability (plugins can modify render trees before output), testability (JSON trees are easy to assert against), consistent output.

**Decision Log ref:** "Render Elements (JSON, not HTML)" -- prevents XSS and enables alterability. Reversal cost: High.

---

## 4. UUIDv7 IDs

**Trovato approach:** All entity IDs are UUIDv7 (time-sortable, random). No sequential integers anywhere. B-tree index locality is preserved because UUIDv7 is monotonically increasing within a time window.

**Why:** Sequential IDs leak information and allow enumeration (`/item/1`, `/item/2`, and so on). UUIDv7 keeps time-sortability (for index locality and natural ordering) without that risk. Two stages never create colliding IDs. Two stages that edit the same item can still conflict, and publish detects that (see Section 5).

**Benefits:** No enumeration attacks, safe cross-environment ID merging, no ID collisions between stages, self-documenting creation time.

**Decision Log ref:** "UUIDv7 for all entity IDs" -- eliminates enumeration, time-sortable, merge-safe. Reversal cost: High.

---

## 5. Stages, Not a Published Flag

**Trovato approach:** Every item carries a `stage_id` column. The `live` stage is production. Other stages (draft, campaign, etc.) are first-class entities with their own item revisions via `stage_association`. Publishing a stage atomically moves its content to live, with conflict detection. `stage_deletion` tracks staged deletes.

**Why:** Content staging is a basic editorial need. Building it into the data model from day one means every query, cache key, and access check is stage-aware.

**Benefits:** True content staging, preview environments, campaign workflows, atomic publish, conflict detection.

**Decision Log ref:** "Stage Schema" -- draft is a stage, not a boolean flag. Reversal cost: High. Also: "Stage as staging replacement" -- single instance serves both staging and production.

---

## 6. An `is_admin` Role Property

**Trovato approach:** As in Drupal 8 and later, a role carries an `is_admin` property and a user holding any such role has every permission. The installer and the upgrade create the `administrator` role with it. There is no flag on the account and no magic user ID. The site always keeps an active user holding such a role.

**Why:** An explicit boolean is self-documenting and queryable. Admin status does not depend on which ID a user happened to get, and no user ID is special.

**Benefits:** Multiple admins without special casing, no magic numbers, survives UUID migration, visible in admin UI.

**Decision Log ref:** "`is_admin` boolean replaces User 1 magic", then moved from the account to the role (BG94) so per role settings apply to administrators. Reversal cost: Low.

---

## 7. SeaQuery AST, Not String SQL

**Trovato approach:** Gather uses SeaQuery to build queries as an AST (Abstract Syntax Tree). The AST is converted to SQL only at execution time via `PostgresQueryBuilder`. There is no string concatenation in query building. The WIT interface for plugins uses structured DB operations (`db_select`, `db_insert`), never raw SQL (except behind the `raw_sql` permission).

**Why:** SQL injection is the second most common web vulnerability. AST-based query building makes it structurally impossible in the query engine. Plugins can't inject SQL because the WASM boundary only accepts structured operations.

**Benefits:** SQL injection prevention by construction, database-portable query representation, composable query modifications via AST manipulation.

**Decision Log ref:** "SeaQuery for Gather" -- AST-based SQL, no string concatenation. Reversal cost: Medium. Also: "Structured DB API in WIT" -- prevents SQL injection from untrusted plugins. Reversal cost: High.

---

## 8. Argon2id Password Hashing

**Trovato approach:** Argon2id with memory-hard parameters. Argon2id is the current OWASP-recommended algorithm, resistant to GPU-based brute forcing and side-channel attacks.

**Why:** Fast hashes can be cracked in seconds on modern hardware. Argon2id's memory-hard design makes brute forcing economically infeasible.

**Benefits:** State-of-the-art password security, resistance to GPU/ASIC attacks, configurable work factors.

**Decision Log ref:** "Argon2id for passwords" -- current best practice, memory-hard. Reversal cost: Low (add new algorithm, keep fallback).

---

## 9. Redis Sessions

**Trovato approach:** Sessions stored in Redis via `fred` (Redis client) and `tower-sessions-redis-store` with native TTL expiration. No cleanup cron needed for session expiration -- Redis handles it automatically. Multi-server deployments share sessions via the same Redis instance.

**Why:** Redis is built for session storage: fast reads, automatic expiration, horizontal scaling. Database sessions add unnecessary load to the primary datastore.

**Benefits:** Automatic TTL-based expiration, reduced database load, multi-server session sharing, sub-millisecond session reads.

**Decision Log ref:** "Redis for sessions" -- TTL expiration native, multi-server ready. Reversal cost: Low (swap to Postgres-backed sessions).

---

## 10. Handle-Based WASM Data Access

**Trovato approach:** Two data access modes across the WASM boundary:
- **Handle-based (default):** Plugin receives an opaque `i32` handle. Reading/writing fields calls host functions (`item_get_field`, `item_set_field`) that cross the WASM boundary one field at a time. Minimal serialization overhead per call.
- **Full serialization (opt-in):** Entire data structures serialized as JSON across the boundary. Used for complex mutations like form alter where plugins need to restructure the entire object.

**Why:** Serializing large JSON objects across the WASM boundary for every tap invocation would add 10-50ms per call on complex items. Handle-based access avoids this for the common case (reading a few fields to build a render element). Full serialization remains available for cases that genuinely need the whole object.

**Benefits:** ~5x performance improvement for typical item view taps, reduced memory allocation, SDK abstracts the mode choice from plugin authors.

**Decision Log ref:** "Handle-based data access (default)" -- avoids serialization bottleneck. Reversal cost: High. Also: "Pooled Stores" -- solves `!Send` concurrency issues. Reversal cost: High.

---

## 11. Two-Tier Cache

**Trovato approach:** L1 = Moka in-process cache (10,000 entries, 60s TTL). L2 = Redis (300s TTL). Tag-based invalidation instead of named bins. Lua scripts in Redis provide atomic tag-based clearing.

**Why:** A database backed cache defeats the purpose when the database is the bottleneck. In-process L1 avoids network round-trips for hot data. Redis L2 provides shared cache across multiple server instances.

**Benefits:** Sub-microsecond L1 hits, shared L2 across instances, tag-based invalidation for precise cache clearing, no database load from cache reads.

**Decision Log ref:** "Cache tags" -- structured invalidation prevents both stale data and over-clearing. Reversal cost: Medium.

---

## 12. PostgreSQL Only

**Trovato approach:** PostgreSQL-only. The codebase uses PostgreSQL-specific features extensively: JSONB columns and operators for field storage, `gen_random_uuid()` for ID generation, recursive CTEs for category hierarchy, `tsvector`/`tsquery` for full-text search, GIN indexes, `FOR UPDATE SKIP LOCKED` for queue processing, and expression indexes on JSONB paths.

**Why:** Supporting multiple databases means using the lowest common denominator of SQL features. PostgreSQL's JSONB is the foundation of Trovato's field storage model -- there is no MySQL equivalent with comparable query performance. Recursive CTEs, full-text search, and expression indexes are all PostgreSQL features that would require entirely different implementations on other databases. The database abstraction overhead is not worth it when the architecture depends on PostgreSQL-specific capabilities.

**Benefits:** Full use of PostgreSQL's advanced features, simpler codebase (no database abstraction layer), better performance (no lowest-common-denominator SQL).

**Trade-off:** A site must run on PostgreSQL. A site on another database needs a data migration to PostgreSQL first.

**Decision Log ref:** "JSONB for field storage" and "PostgreSQL full-text search" -- both decisions that lock Trovato to PostgreSQL.

---

## 13. Additive Preprocess Taps

**Trovato approach:** The design is that preprocess taps return additions, not mutations, and the kernel merges them into the template context without removing or overwriting variables set by another plugin. `tap_preprocess_item` is in the WIT and the kernel does not dispatch it yet. Which context keys a plugin may overwrite is still undecided (see `KNOWN-ISSUES.md`).

**Why:** A plugin that overwrites another plugin's variables causes hard-to-debug theme issues. The additive model is meant to preserve each plugin's contributions.

**Benefits:** No clobber bugs, predictable template variables, easier debugging.

**Decision Log ref:** "Additive preprocess taps" -- plugins return additions, not mutations. Reversal cost: Low (change to mutation model if needed).
