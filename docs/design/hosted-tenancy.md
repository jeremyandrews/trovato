# Hosted Tenancy: One Install, Many Sites by Host Name

**Status:** Parts 1 to 11 are built (see "What was built" at the end). Since
BG57 (2026-12-12) the design's rule is that every site is self contained and
can move to another install; "The self contained rule" states it, the
Inventory classifies every table, file area, setting and registry against
it, "Violations" lists what `main` still does against it, and "Self
contained part plan" is the work that closes them, ending with a site moved
between two installs in CI.
**Read against:** `origin/main` at `62ea92f3` for the BG57 inventory (every
violation rechecked in the code at that commit), brought up to date at
`8a094275` for what BG56 (accounts per site) landed; parts 1 to 11 were read
against the commits their own sections name. Informed by
[bottega-needs.md](bottega-needs.md) rows BL-129 to BL-134.

## Goal

One Trovato process serves many sites, each chosen by the request's host name,
with content, settings, aliases, comments, files, caches and roles isolated
per site, new sites created without a restart, and a single-site install
behaving exactly as it does today. Every site is self contained: its rows,
files and settings can leave one install and arrive on another with nothing
else, so sites move between installs as they grow and load is balanced. Out
of scope: signup and billing (BG5), members-only posts, newsletters, abuse
handling, self-service custom domains.

## The self contained rule

**The rule.** A site is self contained when its rows, files and settings can
be exported from one install and imported into another install of the same
kernel version with nothing else, ids unchanged, and serve identically. Every
table, file path, setting, cache, job, route and registry is judged by that
test.

**Two kinds of thing, no third.**

- **The site's data:** everything a visitor or a member of the site can see
  or change, and everything the site's content references. Its items and
  revisions, comments, categories and tags, aliases, redirects, menus, tiles,
  gathers, item types, text formats, categories and stages, group types and
  groups, roles and grants, accounts (BG56), files, settings, domains, the
  plugins it runs and their per site rows, and its own look (a child theme of
  an installed base theme).
- **The operator's install:** kernel code, plugin code (the catalogue) and
  the definitions that code ships (see "Catalogue definitions, templates and
  a site's own"), installed base themes as code, the job queue's machinery,
  the operator accounts of the main site, the install wide access rule
  blocklist, and infrastructure settings (`DATABASE_URL`, `REDIS_URL`,
  `SITE_URL`, `NETWORK_HOST`, mail transport, file store, `ENCRYPTION_KEY`).

"Shared definitions a site inherits live" is not a kind: this design removes
it. A site never reads a row the operator can change on the network and
expect the change to show on the site, and a site never depends on a row of
the network that another install might hold differently.

**What changed on 2026-12-12, and why.** Until then this design split the
install into "shared across the whole network" and "per site": accounts,
sessions and network roles were global, and item types, gathers, text
formats, categories, stages, group types and search settings were network
rows every site inherited, with a site allowed definitions of its own beside
them (parts 8 and 9). That kept rows few and one account working on every
site. Jeremy ruled on 2026-12-12 that sites move between base installs as
they grow and load is balanced, so each site must be fully self contained,
accounts included. A site that uses an inherited definition cannot be lifted
out: the target install's definition of that name may differ or not exist.
The sections below that still describe inheritance (Roles, WebAuthn and
login, Uniqueness per site, Per-site settings, the part sections) are
amended at their head; the part sections are kept as the history of what was
built.

## Problem statement recheck (part 1)

Every fact in the prompt's "The problem" section was re-verified directly
against this `main` (file/line citations below) and still holds, with one
addition the prompt did not call out:

- `site_config` already carries a `tenant_id` column (migration
  `20260330000007`) and `SiteConfig::get_for_tenant`
  (`crates/kernel/src/models/site_config.rs:141`) already filters by it with a
  default-tenant fallback. But the table's primary key is still `key` alone
  (`crates/kernel/migrations/20260215000001_create_site_config.sql:6`), and
  `SiteConfig::set` / `config_storage/direct.rs::save_variable` both
  `ON CONFLICT (key)` (`site_config.rs:183`, `direct.rs:530`). So a second
  tenant can never get its own row for a key another tenant already set —
  reads are half-wired, writes are not. This is exactly the schema blocker
  the prompt names; it is slightly further along than "ignores the tenant"
  suggests, and the fix is the same either way: widen the primary key.
- `redirect` (`plugins/trovato_redirects/migrations/001_create_redirect.sql`)
  still has no `tenant_id` and no query-string matching column — no other run
  has landed changes there yet. If one lands before this design's part 3
  merges, its migration must add `tenant_id` the same way `20260330000007`
  did for kernel tables, and the scoping work below still applies unchanged.
- `docs/design/bottega-needs.md` exists (an audit from an earlier docs-only
  run). Its tenancy rows (BL-129 "what tenancy means for the plugin contract
  and stored data", BL-130 "own address", BL-131 "own theme", BL-132 "roles
  per site", BL-133 "create without restart", BL-134 "routes/feeds without
  restart") are the backlog rows this design closes. This doc is written to
  answer BL-129 specifically, since the audit named it the one gap that must
  be settled before 1.0.
- `check_redirect` (`crates/kernel/src/middleware/redirect.rs:30-38`) skips
  `/admin`, `/api`, `/static`, `/files`, `/file`, `/install`, `/oauth`,
  `/health`, `/` — confirmed it does **not** skip `/user`, matching the
  prompt's phishing concern exactly.
- `resolve_tenant` is exported from `middleware/mod.rs:42` but has zero
  callers in `main.rs`; `TenantResolution` is `Default` or `Header` only.
  `with_tenant` (`gather/query_builder.rs:100`) and `tenant_stage_key`
  (`cache/mod.rs:140`) have zero callers anywhere.
- `roles`, `role_permissions`, `user_roles` (migration `20260212000002`) carry
  no `tenant_id`, confirmed. `user_tenant` (migration `20260330000008`) has no
  role column, confirmed.

## Inventory

Built by BG57 from the code at `62ea92f3`, not from this document: every
table a kernel migration creates (169 migrations), every table a plugin
under `plugins/` creates (test plugins under `plugins/test_*` left out),
every install wide value `crates/kernel/src/config.rs` reads, every cache
and registry `AppState` builds at startup, every router builder, and every
file area. The table list was taken from a scratch PostgreSQL 16 database
migrated by `trovato migrate` at that commit (105 tables) plus nine it
did not create: `item_embeddings` (created only where `pgvector` is
installed, which the scratch database was not) and the tables of plugins
that migration did not reach (`book_page`, `doc_ingest_mapping`,
`doc_ingest_status`, `external_identity`, `pagefind_index_status`,
`record_event`, `record_leak`, `record_legacy`): 114 tables. The
`trovato_record_ref` tables are a reference plugin's (off by default, but it
ships). The thirteen tables of the test plugins under `plugins/test_*`
(`b71_form_submits`, `b83b_form_submits`, `b83b_refuse_forms`, `bg54_coded`,
`bg54_note`, `callee_owned`, `pb_live_call`, `pb_live_counter`,
`pb_live_signup`, `tlt_marker`, `tov_club`, `tov_manager`, `tpa_notes`) are test
fixtures, never on an install, and are not counted; the guard of part S3
names them as fixtures so it still covers every table a migration creates.

**Kinds.** *site*: every row is one site's data. *operator*: the install's
own, never exported. *both*: the site's rows are its data, the network's
rows (`tenant_id` `NULL` or the main site) are the operator's.
"Export by" says how a move finds a site's rows: its own `tenant_id`, a join
to a row that has one (`via item`, `via user`, `via role`, `via group`,
`via stage`), `rebuilt` (derived, built again on the target), `not
exported` (transient, drained or reissued: queues, outboxes, tokens, locks)
or `catalogue hash` (code shipped, see "Catalogue definitions, templates and
a site's own"). "Violation" names the entry under "Violations" below.

**Counts.** 144 tables: 96 site, 21 both, 27 operator (site_stage, S9; site_gather_query, S7, which made gather_query the operator's; comment_search_fields and comment_search_pending, BG11 part 11; category, site since S8; comment_link_name, BG11 part 10; search_index_incomplete, B663; `category_tag_hierarchy` a view since BG11 part 13; site_lens_config and site_search_field_config, S11, which made lens_config and search_field_config the operator's; audit_network_actor and audit_placing, S26; catalogue_split, S5; template_origin and catalogue_definition, S4; trovato_release, B552; ai_provider_key, B607; write_probe; menu, BG100; site_theme_revision and site_theme_live, themes part (o1); site_static_file, BG85h; item_kind, BG11 part 5a; item_aggregate and item_tag_index, BG11 part 7; item_tag_parent, BG11 part 12; the three inbound tables, B484a; gather_export_job, BG11 part 15; tile_placement, BG15 part 14, and `tile` gone, BG15 part 15; the three OAuth tables, B419g; image_set, B478h; `file_reference` gone, BG15 part 6b; `item_translation` a view since BG167; 114 and 82 when written; S3 added `item_embed_state`, which plugin `trovato_semantic` migration 003 creates beside `item_embed_status`). 48 of them carry an
open violation (several share one). 32 violations in all, each with its
part; BG56 (`8a094275`) closed V1, V2 and V4 and the mail link half of V30,
S4 closed V6, S5 closed V7, S7 closed V9 and V10, S8 closed V11, S9 closed V12, S26 closed V3
and V29, and S11 closed V14 and V15, so 19 are open.

### Tables

| Table | Kind | Names its site today by | Export by | Violation | Note |
|---|---|---|---|---|---|
| `access_rule` | operator | none | - | - | install wide blocklist (decision 2) |
| `account_audit_key` | operator | none | - | - | one secret row for the erasure ledger |
| `admin_preference` | site | `user_id` | via user | - | a person's admin screen preferences |
| `ai_conversation` | site | `tenant_id` | `tenant_id` | - | part 6 |
| `ai_proposal` | site | `conversation_id` | via conversation | - | follows its conversation |
| `ai_provider_key` | both | `tenant_id` | `tenant_id`, resealed | V31 | sealed under `ENCRYPTION_KEY`, bound to the site and the provider's address (B607) |
| `ai_usage_log` | site | `tenant_id` | `tenant_id` | - | AI spend; each site's budgets read its own rows (B607) |
| `api_tokens` | site | `user_id` | via user | - | moves with its account |
| `audit_log` | site | `tenant_id` (nullable) | `tenant_id` | - | plugin `trovato_audit_log`; a row with no site is the operator's and is not exported; a site reads and never writes it (S26) |
| `audit_network_actor` | operator | `tenant_id` | - | - | who acted in a row a network administrator left on a site; stays with the operator when the site moves (S26) |
| `audit_placing` | operator | none | - | - | how far the task that finds the site of older audit rows has read (S26) |
| `background_turn` | operator | none | - | - | which site the last background claim served, per resource (BG66b) |
| `site_gather_query` | site | `tenant_id` | `tenant_id` | - | every site's own gathers, the main site's included, keyed `(tenant_id, query_id)` (S7) |
| `site_item_type` | site | `tenant_id` | `tenant_id` | - | every site's own types, the main site's copies of catalogue types included (S5) |
| `site_text_format` | site | `tenant_id` | `tenant_id` | V8 | no-shadow trigger |
| `site_theme_live` | site | `tenant_id` | `tenant_id` | - | themes part (o1): the live revision of a site's theme; only the kernel writes it |
| `site_theme_revision` | site | `tenant_id` | `tenant_id` | - | themes part (o1): a site theme's immutable revisions; only the kernel writes it |
| `book_page` | site | `tenant_id` (trigger) | `tenant_id` | V25 | plugin `trovato_book`; raw SQL open |
| `catalogue_split` | operator | none | - | - | which kinds of definition the first start after the upgrade divided between the catalogue, the templates and the sites (S5) |
| `catalogue_definition` | operator | none | - | - | what the kernel and each plugin ship: owner, kind, id and shipped SHA-256 (S4) |
| `category` | site | `tenant_id` | `tenant_id` | - | keyed `(tenant_id, id)` since S8 |
| `category_tag` | both | `tenant_id`; Live is every site's | `tenant_id` | - | the rows of the stages |
| `category_tag_hierarchy` | site | `tenant_id` | `tenant_id` | - | part 2 |
| `comment` | site | `tenant_id` | `tenant_id` | - | part 2 |
| `comment_link_name` | both | `tenant_id` | `tenant_id` | - | the names a comment type has used for links, `NULL` for a type every site reads, the main site for a template; a trigger on both type tables writes and reads it, so a move writes the names before the types (BG11 part 10) |
| `comment_search_fields` | site | `tenant_id` | rebuilt | - | the fields of a comment type whose comments' search entries cron makes again, because the type says something else of them; an entry is made where its comment is written, so a move leaves it out (BG11 part 11) |
| `comment_search_pending` | site | via `host_id` | rebuilt | - | replies whose search entries cron makes again, because too many stand under a comment that was hidden or shown; an entry is made where its comment is written, so a move leaves it out (BG11 part 11) |
| `config_revision` | both | `tenant_id` | `tenant_id` | - | settings revisions |
| `config_stage_association` | site | `stage_id` | via stage | - | no `tenant_id`; a trigger holds the stage to the site |
| `config_translation` | site | none | `tenant_id` | V18 | plugin `trovato_config_translation` |
| `data_export_job` | both | `tenant_id` (nullable) | not exported | - | expired before a move; archives under `data-export/` |
| `gather_export_job` | both | `tenant_id` (nullable) | not exported | - | background gather exports; expire 24 hours after they finish, parts under `data-export/gather/` |
| `doc_ingest_mapping` | site | none | `tenant_id` | V26 | plugin `trovato_doc_ingest`; keyed by item type |
| `doc_ingest_status` | site | `tenant_id` (trigger) | `tenant_id` | V25 | plugin `trovato_doc_ingest` |
| `editing_lock` | site | `tenant_id` (trigger) | not exported | - | plugin `trovato_content_locking`; transient |
| `email_verification_tokens` | site | `user_id` | not exported | - | transient; reissued |
| `erased_account` | site | `tenant_id` (nullable) | `tenant_id` | - | the account row is gone; an entry from before S26 names no site and is not exported |
| `external_identity` | site | `tenant_id` | `tenant_id` | V26 | plugin `trovato_oidc_login`; not declared in `site_tables` |
| `file_managed` | both | `tenant_id`; `uri` prefix | `tenant_id` + prefix, with `public_path` (S16) | V23 | main site files have no prefix |
| `form_state_cache` | operator | none | - | - | transient form state |
| `gather_query` | operator | none | catalogue hash | - | what the code ships (S7) |
| `geocode_cache` | operator | none | - | - | provider answer cache |
| `group_membership_role` | site | group | via group | - | no `tenant_id`; refused to plugins |
| `group_relationship` | site | `tenant_id` | `tenant_id` | - | part 7 |
| `group_stats` | site | group | via group | - | derived counts |
| `group_type` | both | `tenant_id`; NULL network | `tenant_id` | V13 | network types read live |
| `image_set` | site | none | `tenant_id` | V26 | plugin `trovato_image_styles` (B478h) |
| `image_style` | site | none | `tenant_id` | V26 | plugin `trovato_image_styles` |
| `import_job` | site | `tenant_id` | not exported | - | job history; transient |
| `inbound_endpoint` | operator | none | - | - | provider event endpoints, B484a |
| `inbound_event` | both | `tenant_id` | not exported | - | provider events, B484a |
| `inbound_route` | both | `tenant_id` | not exported | - | a plugin's provider account to site routes, B484a |
| `item` | site | `tenant_id` | `tenant_id` | - | part 2 |
| `item_accessibility` | site | `item_id` | via item | - | derived |
| `item_aggregate` | site | none | rebuilt | - | maintained counts (BG11 part 7); keys name per site tags and items, rebuilt by `trovato aggregates rebuild` |
| `item_counter` | site | `item_id` | via item | - | view counts |
| `item_embed_status` | site | none | via item | V26 | plugin `trovato_semantic` |
| `item_embed_state` | site | none | via item | V26 | plugin `trovato_semantic`; replaced `item_embed_status` for the plugin bookkeeping (S3 found it missing) |
| `item_embeddings` | site | `tenant_id` | `tenant_id` | - | derived; rebuildable |
| `item_field_index` | site | `item_id` | rebuilt | - | derived field index |
| `item_kind` | operator | none (catalogue) | catalogue hash | - | the item kinds, a registry of rows seeded by the migration (BG11 part 5a) |
| `item_reference` | site | `tenant_id` | `tenant_id` | - | written by item saves |
| `item_revision` | site | `tenant_id` | `tenant_id` | - | part 2 |
| `item_tag_index` | site | `tenant_id` | `tenant_id` | - | written by item saves; the tag page's ordered copy (BG11 part 7) |
| `item_tag_parent` | site | `tenant_id` | `tenant_id` | - | written by item saves; the parents of a tag item, an index of its `parent` field (BG11 part 12) |
| `item_translation` | view | - | - | - | a view of the translation items since BG167; the plugin's table before |
| `item_type` | operator | none (catalogue) | catalogue hash | - | the catalogue, which every site reads until it changes a type; `template` marks the main site's own types, which no other site reads (S5) |
| `item_unique` | site | `tenant_id` | `tenant_id` | - | unique field claims |
| `language` | both | none | `tenant_id` | V18 | one language set per install |
| `lens_config` | operator | none (catalogue) | catalogue hash | - | the lenses plugins ship, which every site draws until it has its own (S11) |
| `locale_string` | both | none | `tenant_id` | V18 | plugin `trovato_locale` |
| `mail_outbox` | both | `tenant_id` | not exported | - | drained before a move |
| `mail_suppression` | operator | none | - | - | deliverability, by address |
| `menu` | site | `tenant_id` | `tenant_id` | - | keyed by site and name |
| `message_outbox` | both | `tenant_id` | not exported | - | drained before a move |
| `not_found_log` | site | `tenant_id` | `tenant_id` | - | B585 |
| `oauth_client` | site | none | `tenant_id` | V26 | plugin `trovato_oauth2` |
| `oauth_consent` | site | `tenant_id` | not exported | - | plugin `trovato_oauth2`; tokens name the site's address, so people consent again after a move |
| `oauth_registered_client` | site | `tenant_id` | not exported | - | plugin `trovato_oauth2`; a client registers again |
| `oauth_token_family` | site | `consent_id` | not exported | - | plugin `trovato_oauth2`; transient |
| `pagefind_index_status` | site | none | rebuilt | V16 | plugin `trovato_search` |
| `password_reset_tokens` | site | `user_id` | not exported | - | transient |
| `pending_file_erasure` | operator | none | - | - | storage retry queue |
| `plugin_site_policy` | operator | none | - | - | catalogue policy |
| `plugin_migration` | operator | none | - | - | plugin schema versions |
| `plugin_permission` | operator | none | - | - | declared by plugin code |
| `plugin_queue` | both | `tenant_id`; NULL network | not exported | - | drained before a move |
| `plugin_status` | operator | none | - | - | catalogue enablement |
| `plugin_tenant` | site | `tenant_id` | `tenant_id` | - | which plugins the site runs |
| `recovery_codes` | site | `user_id` | via user | - | account recovery |
| `recovery_email_challenges` | site | `user_id` | not exported | - | transient |
| `record_event` | site | none | - | - | reference plugin `trovato_record_ref`, off by default |
| `record_leak` | site | none | - | - | reference plugin `trovato_record_ref`, off by default |
| `record_legacy` | site | none | - | - | reference plugin `trovato_record_ref`, off by default |
| `redirect` | site | `tenant_id` | `tenant_id` | - | plugin `trovato_redirects`; part 3 |
| `role_permissions` | both | role | via role | V5 | network roles' grants reach sites |
| `roles` | both | `tenant_id`; NULL network | `tenant_id` | V5 | the network's implicit roles' network only grants reach sites |
| `scheduled_timer` | both | none | `tenant_id` | V27 | unique per (owner, name) |
| `search_chunk` | site | none | rebuilt | V16 | static index ledger |
| `search_daily` | site | `tenant_id` | `tenant_id` | - | part 6 |
| `search_field_config` | operator | none (catalogue) | catalogue hash | - | the search weights plugins ship, which every site reads for a type until it sets one (S11) |
| `search_index_file` | site | none | rebuilt | V16 | static index ledger |
| `search_index_incomplete` | site | none | rebuilt | V16 | static index ledger |
| `search_index_queue` | site | none | rebuilt | V16 | static index queue |
| `search_index_state` | site | none | rebuilt | V16 | static index ledger |
| `search_page` | site | none | rebuilt | V16 | static index ledger |
| `search_page_terms` | site | none | rebuilt | V16 | static index ledger |
| `search_query_daily` | site | `tenant_id` | `tenant_id` | - | part 6 |
| `security_audit_log` | operator | none | - | - | operator log; kept on the source |
| `site_config` | both | `tenant_id`; falls back to network | `tenant_id` | V19 | network rows hold infrastructure |
| `site_lens_config` | site | `tenant_id` | `tenant_id` | - | a site's own lenses (S11) |
| `site_search_field_config` | site | `tenant_id` | `tenant_id` | - | a site's own search weights, a type's whole set (S11) |
| `site_stage` | site | `tenant_id` | `tenant_id` | - | the name a site gave its stage, and its default mark (S9) |
| `site_static_file` | both | `tenant_id`; `uri` prefix | `tenant_id` + prefix | - | a site's own files under `/static/` (BG85h); a deleted row queues its object for removal |
| `stage_config` | site | stage tag | via stage | - | no `tenant_id`; the stage's tag names its site |
| `stage_deletion` | site | `stage_id` | via stage | - | no `tenant_id`; a trigger holds the stage to the site |
| `stage_item_revision` | site | item, stage | via item | - | no `tenant_id`; a trigger holds the stage to the site |
| `stage_publish` | site | `tenant_id` | `tenant_id` | - | a trigger holds its stages to the site |
| `stage_published_revision` | site | item, stage | via item | - | no `tenant_id` |
| `stage_retired_copy_translation` | site | item | via item | - | no `tenant_id`; a trigger holds the stage to the site |
| `system_log` | operator | none | - | - | operator log; kept on the source |
| `template_origin` | site | `tenant_id` | `tenant_id` | - | which network template each of a site's copies came from, with its hash (S4) |
| `tenant` | site | `id` | `id` | - | the site itself |
| `tenant_domain` | site | `tenant_id` | `tenant_id` | - | domains travel; DNS moves |
| `text_format` | operator | none (catalogue) | catalogue hash | V8 | read live by every site |
| `tile_placement` | site | `tenant_id` | `tenant_id` | - | BG15 part 14: where a tile item is drawn; only the kernel writes it |
| `tool_invocation` | site | `tenant_id` (nullable) | `tenant_id` | - | tool calls; a row with no site is the operator's and is not exported (S26) |
| `tool_proposal` | site | `tenant_id` | `tenant_id` | - | part 6 |
| `trovato_release` | operator | none | - | - | the release each completed migration run brought the schema to |
| `url_alias` | site | `tenant_id` | `tenant_id` | - | part 3 |
| `user_mail_preference` | site | `user_id` | via user | - | opt outs travel |
| `user_recovery_codes` | site | `user_id` | via user, rehashed | V31 | HMAC keyed from `ENCRYPTION_KEY` |
| `user_roles` | operator | none | - | - | network assignments; default tenant accounts only (BG56) |
| `user_subscriptions` | site | `user_id` | via user | - | item subscriptions |
| `user_tenant` | site | `tenant_id` | `tenant_id` | - | membership of the account's own site (BG56) |
| `user_tenant_role` | site | `tenant_id` | `tenant_id` | - | site assignments |
| `user_totp` | site | `user_id` | via user, resealed | V31 | sealed under `ENCRYPTION_KEY` |
| `users` | both | `tenant_id` (BG56) | `tenant_id` | - | network rows are operators |
| `vote` | site | none | via item or comment | V17 | no `tenant_id` |
| `vote_aggregate` | site | none | via item or comment | V17 | no `tenant_id` |
| `vote_kind` | site | none | `tenant_id` | V17 | install wide definitions |
| `vote_reaction_count` | site | none | via item or comment | V17 | no `tenant_id` |
| `webauthn_credentials` | site | `user_id` | via user | - | `rp_id` names the host |
| `webhook` | site | none | `tenant_id` | V26 | plugin `trovato_webhooks` |
| `webhook_delivery` | site | none | `tenant_id` | V26 | plugin `trovato_webhooks` |
| `write_probe` | operator | none | - | - | one row at a time per server, for `WRITE_PROBE` |

Network rows that are code shipped (`item_type` and `text_format` rows the
kernel and plugins seed, the gathers they seed, the `stages` category's
`live` stage) are the catalogue, read by a site only by identity and hash;
network rows an operator wrote are templates, and the network's categories
and plugin seeded roles are copied into each site. No site reads a network
row an operator can change once parts S4 to S11 land.

### File areas

| Area | Where | Kind | Today | Violation |
|---|---|---|---|---|
| Uploaded files | `UPLOADS_DIR` (local) or `S3_BUCKET`/`S3_PREFIX`; `file/service.rs` `new_storage_uri` | site | `local://{site id, simple}/YYYY/MM/{uuid}_{name}` for an upload on a site; the main site's files have no prefix | - |
| Files an import places | `import/file.rs` `import_file` | site | `local://{site}/{record.path}` in `host` mode, served at `/files/{record.path}` (`public_path`, S16); files imported before S16 (KernelTrap's `kt/...`) stay outside the prefix | V23 |
| Files a config import places | `config_storage/direct.rs` `save_file` | site | under the prefix; the export carries the URI and public path and an import under `--site` keeps them (S16) | - |
| Image style derivatives | `services/image_style.rs` `placed_derivative_uri` | site (rebuilt) | `local://{site}/styles/<style>.<version>/<rest>` for an original under a site's prefix (S16); derivatives made before stay at `styles/<style>.<version>/{site}/...` and are removed with their original | - |
| Unmanaged files | `routes/file.rs` `serve_uploaded_file`, `config.rs` `serve_unmanaged_files` | operator | a stored path with no `file_managed` row is served on the network host only in `host` mode (S16), and on a single site as before | - |
| Base themes | `THEMES_DIR`, `theme/registry.rs` | operator | installed theme code, chosen per site (`theme/choice.rs` `ThemeMap`) | - |
| A site's own static files | `site_static_file`, `file/site_static.rs` | site | `local://{site id, simple}/site-static/{uuid}`, imported by the operator, served under `/static/` on the site's hosts after `STATIC_DIR` (BG85h) | - |
| A site's own look | none | site | only settings (`theme_settings.*`, compiled to `/_theme/{sha}.css`); no site owned templates or assets | V24 |
| Stock templates | `TEMPLATES_DIR`, plugin `templates/`, `theme/engine.rs` `ThemeEngine` | operator | one Tera set for the install | V24 |
| Static files | `STATIC_DIR`, `routes/static_files.rs` `serve_static` | operator | one tree for the install; plugin files filtered by `active_here`; a site's own images and documents are the row above | V24 |
| Members' data exports | `services/data_export.rs` (`local://data-export/{random}/part-N.zip`) | site (not exported) | outside the site's prefix; a move expires the site's export jobs and their archives first (S28) | - |
| Plugin code | `PLUGINS_DIR`, `PLUGIN_OVERRIDES` | operator | the catalogue | - |
| Static search index | `PAGEFIND_OUTPUT_DIR` | site (rebuilt) | one bundle; off in `host` mode | V16 |
| Data directory | `DATA_DIR` | operator | writable scratch | - |

### Settings

Every value `config.rs` reads (`Config::from_settings`, `RuntimeConfig`,
`file_storage_from`, `PluginConfig`, `MailConfig`, `MessageConfig`) is
operator install: they are environment, not rows, and no move carries them.
Those that change what a site serves or where its data lives are the ones a
move has to plan for:

| Setting | Kind | What it means for a site | Violation |
|---|---|---|---|
| `SITE_URL` | operator | account mail links, the WebAuthn relying party and the form action origin are built from it on every host | V30 |
| `WEBAUTHN_RP_ID`, `WEBAUTHN_RELATED_ORIGINS` | operator | passkeys answer for the network's host only | V30 |
| `TEMPLATES_DIR`, `THEMES_DIR`, `STATIC_DIR` | operator | one set for every site; a site's own look cannot live here | V24 |
| `UPLOADS_DIR`, `FILES_URL`, `FILE_STORAGE`, `S3_*` | operator | where a site's prefix lives; a move copies the prefix between stores | - |
| `SERVE_UNMANAGED_FILES` | operator | serves unregistered paths on the network host only in `host` mode (S16) | - |
| `ENCRYPTION_KEY` | operator | seals TOTP secrets (`secret_box.rs`, `models/user_totp.rs`) and AI provider keys (`models/ai_provider_key.rs`); another install cannot open them | V31 |
| `JWT_SECRET` | operator | signs OAuth tokens; a moved site's OAuth clients issue new tokens | - |
| `SMTP_*`, `SLOT_MAIL_TRANSPORT*`, `MESSAGE_SENDER` | operator | transport; the site's name is the sender name since BG52a | - |
| `TENANT_RESOLUTION_METHOD`, `NETWORK_HOST`, `BASE_DOMAIN`, `DOMAIN_CHECK_SECRET` | operator | routing; a site's domains are rows (`tenant_domain`) and move | - |
| `GATHER_MAX_PAGE_SIZE` | operator | caps every gather's page; a target with a lower cap pages a moved site's gathers differently, so the export's manifest records it and the import refuses a lower one | - |
| `CRON_*`, `TIMER_*`, `MAIL_*`, `MESSAGE_*` limits, `CACHE_TTL*`, `PLUGIN_*` limits, rate limits | operator | shared budgets: see "Noisy neighbours" | - |

`site_config` rows are the other settings. The main site's rows are
operator install (they include the infrastructure keys that live in the
database: mail, cron interval, timer settings, search settings). A site's
rows are its data. The violation is the fallback: `SiteConfig::get_for_tenant`
(`models/site_config.rs`) answers the network's row when the site has none,
and its callers (`host/variables.rs`, `routes/external_login.rs`,
`services/doc_convert.rs`, `services/mail_worker.rs`) read the network's
value live; `gather/gather_service.rs` `site_items_per_page` reads
`items_per_page` with `SiteConfig::get` (the network's row) into one cached
value for every site; registration (`RegistrationMode::load`, `user_registration`,
`notify_admin_on_register` in `routes/auth.rs`) and comment settings
(`comment_default_status`, `comment_trust_threshold`,
`comment_notify_authors` in `models/comment.rs`) read the network's row only
(V19).

### Caches and registries

| Item | file and symbol | Kind | Per site today | Violation |
|---|---|---|---|---|
| Content types | `content/type_registry.rs` `ContentTypeRegistry` | both | the catalogue and the main site's templates, plus each site's own (`site_types`, keyed `(site, name)`) | - |
| Text formats | `content/text_format.rs` `REGISTRY` | both | network formats plus `by_site` | V8 |
| Gather definitions | `gather/registry.rs` `Registry` | both | the catalogue once and each site's own by `(site, id)`, all in memory; a change replaces that site's alone | - |
| Gather distinct values, outbound aliases | `gather/gather_service.rs` | site | keyed `(site, key)` | - |
| Live routes | `routes/live.rs` `RouteSet`, `FeedAudiences` | site | one router per site that has gathers of its own, one for every other site | - |
| Categories and tags | `gather/category_service.rs` | site | keyed `(site, category)`; a change clears that site's entries alone | - |
| Permission cache | `permissions.rs` `user_cache` | site | keyed `(site, user)`; on a site, the network's implicit roles' network only grants too | V5 |
| Users | `services/user.rs` cache | both | by account id; each account is one tenant's since BG56 | - |
| Items | `content/item_service.rs` cache | site | by item id, checked against the site | - |
| URL aliases, redirects, navigation | `middleware/path_alias.rs` `EXACT_ALIASES`, `services/redirect.rs` `RedirectCache`, menu cache | site | keyed by site | - |
| Front page | `routes/front.rs` `FrontPageConfig` | site | per site since BG52a | - |
| Page cache, L2 Redis keys | `cache/page.rs` `entry_key`, `cache/mod.rs` `tenant_stage_key` | site | keyed by site | - |
| Theme choice, theme sheets | `theme/choice.rs` `ThemeMap`, `theme/sheet.rs` | site | per site | - |
| Domain directory | `middleware/tenant.rs` `TenantDirectory` | site | host to site; addresses, disabled sites | - |
| Plugins per site | `plugin/site_plugins.rs` `SNAPSHOT` | site | per site policy and switches | - |
| Tap registry, menu registry, field kinds, gather extensions | `tap/registry.rs` `TapRegistry`, `menu/registry.rs` `MenuRegistry`, `content/field_kinds.rs` `FieldKinds`, `gather/extension.rs` `GatherExtensionRegistry` | operator | built from the catalogue, filtered per site by `active_here` | - |
| Declared permissions | `plugin/permission_registry.rs` `PluginPermissionRegistry` | operator | not filtered per site | V28 |
| Assistant scopes | `assistant/registry.rs` `AssistantRegistry` | operator | not filtered per site | V28 |
| Page builder components | `content/page_builder_components.rs` `ComponentRegistry` | operator | built from plugins enabled at startup, not filtered | V28 |
| Plugin tools, admin navigation | `tools/plugin.rs` `PluginTools`, `plugin/admin_nav_registry.rs` `AdminNavRegistry` | operator | not filtered per site | V28 |
| Record types | `content/record_type.rs` `RecordTypeRegistry` | operator | not filtered per site | V28 |
| API description | `state.rs` `openapi` (built from every menu; rebuilt by `set_plugin_route_skips` with the shared skips), served by `routes/api_v1.rs` `openapi_spec` | operator | one document for every host: it lists routes of plugins a site does not run | V28 |
| Page size | `gather/gather_service.rs` `site_page_size` | site | one cached value, the network's | V19 |
| Plugin templates | `theme/engine.rs` `ThemeEngine.tera` | operator | every plugin's templates loaded for every site | V28 |
| Image styles | `services/image_style.rs` `load_style` | site | install wide (`image_style` has no `tenant_id`) | V26 |
| Translations, languages | `services/locale.rs` `LocaleService`, `middleware/language.rs` `LanguageSet` | site | install wide; `prefix_default` from the network's row | V18 |
| WebAuthn relying party | `state.rs` `webauthn`, `services/webauthn.rs` `build_webauthn_with` | operator | built once from `SITE_URL` | V30 |
| Form action origin | `content/filter.rs` `SITE_ORIGIN` | operator | a `OnceLock` from `SITE_URL` | V30 |
| OAuth | `services/oauth.rs` `OAuthService` | site | one signing secret, clients install wide | V26 |
| Cron and timers | `cron/mod.rs` `CronService`, `timer/mod.rs` `TimerService` | operator | one cycle for the install | V27 |

### Routers

`routes/mod.rs` `kernel_router` and `gated_plugin_routes`, `main.rs`'s app
assembly, `api_v1::router`, `file::router`, `static_files::router` and the
other `router()` modules are operator install: the same routes on every
host, each answering from the request's site. `routes/live.rs`
`build_set`/`build_router` builds the dynamic routes (gathers through
`routes/gather_routes.rs` `build_gather_route_router`, feeds through
`routes/feed.rs` `build_feed_router`, plugin routes through
`routes/plugin_api.rs` `build_plugin_routes`, owned vocabularies through
`routes/owned_vocabulary.rs` `router`) per audience: one router per site
that has gathers of its own, which holds those and the catalogue's the site
did not change, and one of the catalogue's alone for every other site. No
gather an operator wrote for the main site is in another site's.

### Redis

Sessions (`session.rs` `create_session_layer`, keyed by session id, and
`services/session_registry.rs` `user_sessions:{user}`) are one store for the
install, and since BG56 a session answers only on its account's own tenant
(V2, closed); they are never exported (a
moved site's people sign in again). Rate limit buckets, login lockout, OAuth
codes, batches, mail webhook tokens, the cron lock and the cache generations
(`cache:gen`) are operator install and shared (see "Noisy neighbours"). The
plugin cache (`plugin:{site}:...`), the group grants cache
(`group:grants:site:{site}:...`) and the page and L2 caches are per site and
rebuilt, never exported.

### Background work

| Item | file and symbol | Carries its site | Violation |
|---|---|---|---|
| Queued jobs | `plugin_queue`, `host/queue.rs`, worker under `tenant_scope::for_job` | yes (`NULL` network wide) | - |
| Plugin timers | `scheduled_timer`, `timer/mod.rs` | yes (`tenant_id`, `NULL` network wide); fires under the site's scope. The name is still unique per `(owner, name)` install wide until the key gains the site (a later release, expand then contract) | V27 (key only) |
| `tap_cron` | `cron/mod.rs` `run_tap_cron_per_site`: in `host` mode once per site on the site's scope, each inside its own time budget | yes | - |
| Kernel cron tasks | `cron/mod.rs` `CronService` | per task; one cycle and one lock | - |
| Mail and message outboxes | `mail_outbox`, `message_outbox`, `services/mail_worker.rs` | yes | - |
| Search index queue | `search_index_queue` | no (static index off in `host` mode) | V16 |
| Imports and data exports | `import_job`, `data_export_job` | yes | - |

## Violations

Each is what `main` does at `62ea92f3` against the rule, with the file and
symbol, and the part of "Self contained part plan" that closes it. Ranked
within each group by what breaks a move.

**Accounts and roles**

- **V1. Accounts are install wide. Closed by BG56** (`8a094275`, migration
  `20261231002300_user_tenant.sql`): every account has a tenant, names and
  addresses are unique within it, and `import --site` takes `user` records.
  What `main` did before: `users` had no `tenant_id`;
  `idx_users_name_unique` and `idx_users_mail_unique` are install wide
  (`20260223000004_username_case_insensitive.sql`,
  `20260223000005_email_case_insensitive.sql`); `models/user.rs`
  `find_by_name` and `find_by_mail` read every account; `import/user.rs`
  `require_network` refused `user` records for a site. Part S1 (BG56).
- **V2. Sessions were not bound to a site. Closed by BG56:** a session whose
  account belongs to another tenant is signed out on that host. Part S1
  (BG56). Sessions are still never exported: a moved site's people sign in
  again.
- **V3. The erasure ledger could not name its site. Closed by S26:** a
  deletion records the account's `tenant_id` beside its id. Entries from
  before stay without one, and a replay erases both kinds. Before it, account data keyed by
  user (`api_tokens`, `webauthn_credentials`, `user_totp`,
  `user_recovery_codes`, `recovery_codes`, `user_mail_preference`,
  `user_subscriptions`, `admin_preference`) follows its account since BG56
  and was exported through it, while `erased_account` held only the deleted
  account's `user_id` and `erased_at`, and the `users` row was gone. Part
  S26.
- **V4. Network assignments applied on every site. Closed by BG56:**
  `models/role.rs` `Role::get_user_permissions` still reads `user_roles` with
  no site filter, and `permissions.rs` honours a network role's `is_admin`
  only off a site (BG94; it was `users.is_admin` before), but
  since BG56 only default tenant accounts hold either (triggers on
  `user_roles`), and they do not sign in on a site's host. Part S1 (BG56);
  S2 asserts it on a site host.
- **V5. The network's implicit roles still grant on sites.**
  `Role::site_anonymous_permissions` and `implicit_grant_holds_on_site`
  (`models/role.rs`) add the network `anonymous user` and `authenticated
  user` roles' network only grants (`NETWORK_ONLY_PERMISSIONS`) on
  every site, read live. Part S2. The three AI permissions no longer do
  (B607): only a site's own roles give them there.
- **V6. Network roles seeded by plugins. Closed by S4:** a new site gets its
  own copy of every ordinary network role, the plugin seeded ones
  (`category_admin`, `comment_moderator`, `media_admin`, `redirect_admin`, and
  `goose_operator` and `goose_viewer` where `goose` is enabled) and those an
  operator wrote, and `trovato site adopt-template` gives one to an existing
  site. `oauth_admin` holds only a network only permission and is not copied.
  What `main` did before: those roles existed only network wide, and a site had
  no copy to assign.

**Definitions a site reads from the network**

- **V7. Item types. Closed by S5:** a site owns its item types, and what
  another site does to one of the same name, the main site included, does not
  reach it. What `main` did before: a site read the network's row live and
  could change none; two triggers refused a site type with a network type's
  name (KernelTrap's `blog` became `kt_blog`); and database functions that
  looked a type up by its name alone read the network's row for a site's own
  type, so the search vector of such an item held its title and its long text
  and nothing else.
- **V8. Text formats.** `content/text_format.rs` gives a site the network's
  formats plus its own; `site_text_format_no_shadow` and
  `text_format_no_shadow` (`20261231001100_blog_text_format.sql`) refuse the
  name. Part S6.
- **V9. Shared gathers. Closed by S7:** a site is served its own gathers and
  what the code ships. Before, `gather_query.tenant_id` `NULL` was shared:
  `owner_admits` served it on every site, and the main site edited it in
  place, changing every site at once.
- **V10. Install wide keys on site rows. Closed by S7** for gathers, which a
  site and an id together name, and by BG15 part 14 for tiles, whose machine
  names are unique within a site's `tile_placement` rows. Before,
  `gather_query.query_id` and `tile.machine_name` were unique across the
  install, so a moved site's gather or tile collided with a target site's of
  the same name.
- **V11. Categories. Closed by S8:** every site has its own, and its tags are
  in them. What `main` did before: `tenant_scope::sql_filter_shared`, called
  from `models/category.rs` and the tag insert, gave every site the network's
  categories; `category.id` was the install wide primary key, so a site's
  tags hung off a network row, and a name the network had no other site could
  use.
- **V12. Stages.** Closed by S9 ("What S9 built"). `models/stage.rs` and
  every read of the `stages` category gave every site the network's stages,
  and the tables of what is in a stage named no site, so one stage held what
  every site had staged and only the main site could publish it.
- **V13. Group types.** `group/service.rs` reads `tenant_id IS NULL OR
  tenant_id = $2`; `group_type_no_shadow` refuses the name. Part S10 (with
  BG52c and BG65).
- **V14. Search field configurations.** Closed by S11: a site's own weights
  are rows of `site_search_field_config`, and `config import --site` takes them.
- **V15. Display lenses.** Closed by S11: a site's own lenses are rows of
  `site_lens_config`.
- **V16. Static search index.** One Pagefind bundle and one ledger
  (`search_page`, `search_page_terms`, `search_index_*`, `search_chunk`,
  `pagefind_index_status`) for the install; off in `host` mode. Part S12
  (BG70).
- **V17. Votes.** `vote_kind` is install wide (`votes/kinds.rs`); `vote`,
  `vote_aggregate` and `vote_reaction_count` have no `tenant_id`, and a vote's
  target is an item or a comment (`target_type`), so a move finds a site's
  votes through either (as `services/data_export.rs` does) until they name
  their site. Part S13.
- **V18. Languages and translations.** `language`, `locale_string`
  (`trovato_locale`) and `config_translation` (`trovato_config_translation`)
  are install wide; `middleware/language.rs` `LanguageSet` is one set and
  reads `prefix_default` from the network's row. Part S14.
- **V19. Settings that fall back to the network.** See "Settings" above:
  `SiteConfig::get_for_tenant` falls back; registration, comment settings
  and the gather page size (`site_items_per_page`) are the network's only. Part S15 (BG52a did name, slogan, front
  page and plugin variables).

**Files and look**

- **V20. A site's files need not live under its prefix. Closed by S16:**
  `import/file.rs` `import_file` stores a site's record at
  `local://{site}/{record.path}` with the record's path as its `public_path`,
  and `config export --site` carries each file's URI and public path, which
  `config import --site` keeps. See "What S16 built".
- **V21. Derivatives outside the prefix. Closed by S16:**
  `services/image_style.rs` `placed_derivative_uri` writes `{site}/styles/<style>/<rest>`
  for an original under a site's prefix.
- **V22. Unmanaged files answer on every host. Closed by S16:** in `host` mode
  `routes/file.rs` `serve_uploaded_file` serves a path with no `file_managed`
  row on the network host only; a site's host serves only its own managed
  files.
- **V23. Existing files outside their site's prefix** (KernelTrap's `kt/...`
  and every file a hosted move imported by path). Part S17.
- **V24. A site cannot carry its own look.** Templates and assets come only
  from `TEMPLATES_DIR`, `THEMES_DIR`, `STATIC_DIR` and plugins
  (`theme/engine.rs`, `theme/registry.rs`, `routes/static_files.rs`); the
  planned child themes (BG30d, BG31c, BG32c, BG33c, BG34c, BG35c, TV3c) would
  have to be installed on any install a site moves to. Parts S18 and S19.
  The images and documents a site's content links to under `/static/` are the
  site's own since BG85h.

**Plugins, logs and links**

- **V25. Raw plugin SQL** over the trigger stamped tables (`book_page`,
  `editing_lock`, `doc_ingest_status`) is not scoped,
  and `host/db.rs` `scoping_for` leaves an undeclared plugin table
  `Scoping::Open` on a site host. Part S20 (BG54b).
- **V26. Plugin tables holding site data without a site:** `oauth_client`,
  `webhook`, `webhook_delivery`, `image_style`, `doc_ingest_mapping`,
  `item_embed_status`, `item_embed_state`, and `external_identity` (has `tenant_id`, not
  declared in `site_tables`). Part S21.
- **V27. Plugin timers and `tap_cron` are network wide.**
  `scheduled_timer` (`20261211000001_create_scheduled_timer.sql`) is unique
  per `(owner, name)` with no site; `cron/mod.rs` dispatches `tap_cron` once
  with a background context. Part S22 (BG66b) closed it: a timer carries its
  site and `tap_cron` runs per site; only the install wide `(owner, name)` key
  stays until a later release.
- **V28. Startup registries are not per site** (see "Caches and
  registries": declared permissions, assistant scopes, page builder
  components, plugin tools, admin navigation, record types, plugin
  templates, and the API description `routes/api_v1.rs` serves). Part S25
  (BG50's list).
- **V29. Logs without a site. Closed by S26:** `audit_log` and
  `tool_invocation` name the site each row is of, and a site's owner reads the
  site's own ("What S26 built"). `ai_usage_log` names its site since B607.
  `system_log` and `security_audit_log` stay operator logs.
- **V30. Links and origins from `SITE_URL`.** Account mail links
  (`routes/password_reset.rs`, `routes/auth.rs`) name the site's own address
  since BG56 (`AppState::base_url`). Still open: the WebAuthn relying party
  (`services/webauthn.rs` `build_webauthn_with`) and the form action origin
  (`content/filter.rs` `SITE_ORIGIN`, `site_relative_action`). Part S27
  (with BG39 and BG40).

**Moving**

- **V31. Secrets bound to the install's key.** `user_totp.secret` is sealed
  by `secret_box.rs` `SecretBox` under `ENCRYPTION_KEY`, and each
  `user_recovery_codes` hash is an HMAC under a key derived from it
  (`services/totp.rs` `hash_recovery_code`); another install can open
  neither. The same holds for `ai_provider_key.sealed` (B607), which a move
  carries only resealed under the operator's transfer key. A sealed secret
  can be resealed on export, but a recovery code
  hash cannot be recomputed without the code. Part S27 keys each account's
  recovery code hashes with a random per account key, stored sealed, so the
  key moves like the TOTP secret; part S29 reseals both on export.
- **V32. No way to move a site.** `trovato site` (`SiteAction` in
  `main.rs`) has `create`, `member`, `role`, `domain`, `disable`, `enable`
  and `plugin`; no read only window, export, import or delete.
  `trovato config export --site` leaves out roles, vote kinds,
  accounts, comments, groups and logs, and remaps nothing; it is a site's configuration, not the whole site. Parts S28 to S30.

## Catalogue definitions, templates and a site's own

Decision 3 of BG57 makes the network's item types, gathers, text formats,
categories (the vocabularies, with `stages`), group types, roles and search field
configurations templates, copied into a site and owned by it, never read
live. BG57 measured what that costs before choosing how.

**Today's network defaults.** A fresh install at `62ea92f3` (`trovato
install`, the in tree plugins built with `ci-build-plugins.sh`, 16 enabled)
and the Studio hosted network (10 sites, kernel `a050b15`, counted read
only) hold the same network definitions: 4 item types (`page` from the
kernel, `blog`, `landing_page`, `media` from plugins), 4 text formats (all
the kernel's), 17 shared gathers (8 `core.*` from the kernel, 9 seeded by
plugins: `blog_listing`, `scheduled_items`, `media_browser` and six admin
lists), 3 categories (`tags`, `topics`, `stages`) with 1 stage tag
(`live`) and its `stage_config` row, 7 network roles of which 5 are not the
implicit ones (16 grants among those 5), 1 display lens, and no group type,
search field configuration or vote kind. Copied whole into a site that is
52 rows.

**Rows and storage, measured.** In a scratch PostgreSQL 16 database, those
52 rows were copied per site into tables of the same shape keyed by
`(tenant_id, key)` (scratch only; nothing in the repository):

| Sites | Rows | Table and index size | of which gathers |
|---|---|---|---|
| 1,000 | 52,000 | 21.5 MiB (22,536,192 bytes) | 13.4 MiB |
| 10,000 | 520,000 | 211 MiB (221,429,760 bytes) | 134 MiB |

That is about 22 KB a site on disk, which is acceptable: one KernelTrap
sized site's items alone are thousands of rows.

**Memory, measured.** Storage is not where it hurts. Every server loads every
gather definition (`GatherService::queries`) and every site's item types
(`ContentTypeRegistry`) at start. The same scratch install with 10,000 sites
(`tenant` and `tenant_domain` rows, the implicit roles their trigger seeds),
`host` mode, a debug build, measured as the resident size after the server
first answered and 200 sites' front pages were served:

| Copies in `gather_query` and `site_item_type` | Resident size | First answer after start |
|---|---|---|
| none (today) | 236 to 239 MiB | 1.7 s |
| for 1,000 sites (17,000 gathers, 4,000 types) | 341 MiB | 3.5 s |
| for 10,000 sites, gathers only (170,000) | 1,093 MiB | 9.2 s |
| for 10,000 sites, gathers and types (40,000) | 1,155 MiB | not timed |

About 88 KiB a site for the gathers and 6.4 KiB for the types, on every
server, before any site's router holds them (the copies sat at paths the
shared gathers serve, so `routes::live` refused to route them and logged
it: the figure is the definitions alone). Copying the code shipped
definitions into every site would cost about 0.9 GiB per server at 10,000
sites and multiply start time by five. That is not acceptable.

**The decision: three kinds of definition.**

1. **Catalogue definitions** are shipped by code: the kernel's (`core.*`
   gathers, the `page` type, the four built in formats, the `live` stage,
   `LIVE_STAGE_ID`) and each plugin's (the types and gathers its migrations
   or taps seed). They are operator install, like the code
   itself. Each is identified by its owner (kernel or plugin), its id and the
   SHA-256 of its canonical JSON, recorded when the code seeds it. A site
   reads them live, by that identity, because the same kernel and plugin
   versions ship the same bytes on every install: the move's version rule
   (see "Moving a site") already requires the target to run them. They are
   immutable on an install: an edit on the main site writes the main
   site's own copy (its own row on the default tenant), never the catalogue
   row, so no operator edit reaches a site.
2. **A site's own definitions** are rows with the site's `tenant_id`, keyed
   `(tenant_id, id)`. A site may own a definition with a catalogue
   definition's id, and its own wins on its host (copy on write: the first
   edit of a catalogue definition on a site stores the site's copy). The
   no-shadow triggers go.
3. **Templates** are definitions an operator wrote on the network (not
   shipped by code). They are copied into a site when it is created, or on
   `trovato site adopt-template <site> <kind> <id>`, and the copy records
   the template's kind, id and hash it came from. No site reads a template
   live. Today's defaults hold no template. The categories `tags`, `topics`
   and `stages` (the `live` stage itself stays the kernel's) and the five
   plugin seeded network roles are cheap and sites edit them (add tags and
   stages, change grants), so they are copied into every site at creation as
   its own rows rather than read from the catalogue: 3 categories and 5 roles
   with 16 grants, none of them loaded at start.

So a new site costs 24 copied rows (about 5 KB, no memory at start). The
copies land with the parts that make each key per site, never before: the
five roles with S4 (a site role's storage name already carries its site),
the three categories with S8 (until then `category.id` is the install wide
key), and the main site's copy of an edited catalogue definition with the
part for its kind (S5 item types, S6 formats, S7 gathers), which drops that
kind's no-shadow rule. A
site's export records which catalogue definitions its content uses with
their hashes, and an import refuses when the target's catalogue holds a
different hash. A site never reads anything the operator can change from a
screen. The rejected alternatives: copying every definition (the memory
above); loading a site's definitions on demand (a statement on a cold
request, and every server still converges on holding them all); an
immutable template table referenced by hash for operator written templates
too (adds a table and a garbage collector for what today is zero rows).

## Files per site

Every site's files live under one prefix in the file store, the site's id in
its simple form (`local://{site}/...`, `{S3_PREFIX}/{site}/...`), so a move
copies one prefix. Part 3 already stores uploads there; S16 makes it true of
every path that writes a file:

- An import `file` record's path is stored under the prefix
  (`{site}/{record.path}`), and the record's own path is kept as the file's
  public path (below), so the URLs the imported content names keep working.
- Image style derivatives go under the original's prefix:
  `{site}/styles/<style>/<rest>`, and so are removed with it.
- `trovato config export --site` carries each file's stored URI and public
  path; import keeps them.
- `SERVE_UNMANAGED_FILES` answers only on `NETWORK_HOST` in `host` mode (and
  on a single site as today). A site host serves only files with a
  `file_managed` row of its own.

**Public path apart from storage key.** `file_managed` gains a nullable
`public_path`: the URL path the file is served at when it differs from its
storage key. Serving (`routes/file.rs`) looks a request up by public path
within the request's site, then by storage key, so two sites may each serve
`/files/kt/logo.png` and the bytes stay under each site's prefix. `NULL`
keeps today's behaviour, so a single site changes nothing.

**Migrating existing files (S17).** `trovato files relocate --site <site>
[--dry-run]` finds the site's `file_managed` rows whose URI is not under its
prefix, copies each object to `{site}/{old key}`, checks the copy's SHA-256,
then in one transaction per batch sets `uri` to the new key and
`public_path` to the old URL path, and deletes the old object only after
the commit (through the existing `pending_file_erasure` retry queue, so a
storage failure retries rather than losing bytes). Derivatives are not
copied; they are rebuilt. Rerunning finds nothing to do. The main site's
own files stay where they are: the main site is the operator's and does
not move. On the Studio hosted install this covers KernelTrap, jibnotes,
rudere, the groups site, umami, AgriturismoPuro, travel and trovato-rs,
whose moves imported files by path.

## A site's own look

A site's look is a child theme of an installed base theme: its settings
(today), plus templates that override the base theme's and assets
(stylesheets, images, fonts). **Decision: the child theme is the site's
data.** Its manifest (`theme.toml`: name, base theme and the base theme's
version) is a row, `site_theme`, keyed by site; its templates and assets are
files under the site's prefix (`{site}/theme/templates/...`,
`{site}/theme/static/...`), stored and checked like any upload: MIME
allowlist, size ceiling, SHA-256 recorded. It moves with the site's files
and rows and needs nothing on the target but the base theme, which is
operator install and named with its version in the export's manifest
(import refuses when the target lacks it or has another version).

- **Who writes it.** Until 1.0 only the operator loads a child theme:
  `trovato site theme load <site> <dir>` and `trovato site theme export`.
  A site's owner keeps theme settings only. Opening template upload to owners
  is a later decision (below).
- **What a template may do.** Checked when loaded: only names the base
  theme has (an override, never a new route or page); `extends`, `include`
  and `import` resolve only within the site's own set and its base theme;
  every `| safe` carries a `{# SAFE: reason #}` comment, as the repository's
  own templates must; Tera's parse must succeed. A template that fails any
  check refuses the whole load.
- **Rendering.** A site with a child theme renders with a Tera instance of
  its own, built on first use from the base theme's templates plus the
  site's overrides, cached keyed by site and the set's content hash in one
  process wide cache bounded by entries and by an estimate of their bytes
  (a setting), least recently used first out, so a server's memory for
  child themes stays bounded however many themed sites it serves; an
  evicted site's theme is built again on its next request. S19 measures one
  instance's size and the rebuild time at 1,000 themed sites. The site's templates are never added to the shared
  `ThemeEngine`, so no template of one site can be reached, included or
  extended from another. Assets are served at `/_theme/{hash}/{path}` on the
  site's own host only, with the immutable cache headers the stylesheet
  already uses.

**Trust trade off.** Storing templates as data is what lets the look move
with nothing else: the alternative (a theme package installed on the
install, recorded in the export, import refused when the target lacks it)
keeps every child theme operator code, vetted by the operator, but makes a
move depend on installing that package on the target first, which is the
"something else" the rule forbids, and it puts one site's theme on disk
beside every other site's. The cost of data is that a template is close to
code: it prints whatever its render context holds (only the site's own
request), it can loop (render time), and `| safe` can put script on the
site's own pages (the content security policy limits what runs). With the
operator as the only writer that is the trust the install already gives its
base themes. Letting a site's owner upload templates needs a render time
budget per site and the `| safe` check enforced, and is not part of this
plan.

## Moving a site

The move is the operator's, run from the CLI on both installs. The commands
(BG58 named the same; these are the design's):

1. `trovato site freeze <site>` on the source starts the read only window,
   in two steps. First it closes the site to new work: every request is
   served from what is stored, every write (a form post, an API write, a sign
   in that would write, a plugin write) answers `503` with `Retry-After` and
   a plain message, and nothing new is queued, mailed or scheduled for the
   site. Then it drains: the site's jobs already queued or running, its timers
   already due and its outboxes run to the end (a job that fails is dead
   lettered as usual and listed), its members' data export jobs are expired
   with their archives, and only then are the site's workers, timers and
   `tap_cron` paused and the site marked frozen. The command waits for the
   drain and reports what ran and what was dead lettered. `trovato site thaw
   <site>` ends the window.
2. `trovato site export <site> --out <dir>` refuses unless the site is
   frozen (which means drained: its queues and outboxes are empty). It
   writes `manifest.json`
   (format version, kernel version, newest kernel migration applied, each
   plugin the site runs with its version and newest migration, the catalogue
   definitions the site uses with their hashes, the base theme and its
   version, `GATHER_MAX_PAGE_SIZE`, the effective plugin set (every plugin
   that runs on the site, by policy and the site's rows), the site's id,
   machine name and domains, per table row counts and
   SHA-256, per file SHA-256), one JSON Lines file per site data table of
   the Inventory in its order, each in primary key order (two exports of an
   unchanged site differ only in the timestamp and in the resealed secrets,
   whose envelopes are drawn fresh each time and are left out of the
   comparison: the manifest checksums the plaintext's SHA-256 for them, not
   the envelope), the site's files under its
   prefix, and its plugins' rows from every table they declare per site.
   Rows the Inventory marks "not exported" and every operator row are left
   out; so are sessions. A sealed secret (V31) is opened and sealed again
   under a transfer key the operator passes (`--transfer-key-file`), never
   written in the clear; so is each account's recovery code key (S27). While any table the Inventory lists as site data
   cannot yet be read for one site (a part below not landed), the export
   refuses and names it, rather than move part of a site.
3. Copy the directory to the target (an object store copy of one prefix on
   AWS: `aws s3 sync` of `{S3_PREFIX}/{site}`).
4. `trovato site import <dir> [--transfer-key-file]` on the target checks the
   manifest first: the same kernel version and newest migration, every plugin
   the site runs present at the same version, the same effective plugin set
   (each plugin's policy on the target, with the site's `plugin_tenant` rows,
   must run exactly the plugins the manifest lists: a plugin `required` on
   the target that the site did not run, or one `network_only` there that it
   did, refuses), every catalogue hash and the base theme present, a
   `GATHER_MAX_PAGE_SIZE` no lower, every checksum matching, and no
   collision: each row is checked against every unique key of its table on
   the target, `tenant_id` included where the key has it, so a row collides
   only where it would be refused (the site's own `tags` category does not
   collide with another site's; its id, an item's id or an account's does).
   All collisions are listed. The child theme is put through the same checks
   `trovato site theme load` makes, and the import is operator run, which is
   the theme loader's trust. The target's file prefix for the site must hold
   no object: the import refuses otherwise, stores each file with an
   exclusive create, and on failure removes only the objects it created.
   Then it writes every row in one transaction, creates the site disabled,
   checks counts and checksums against the manifest, and leaves it disabled.
   A failure leaves the target as it was.
5. `trovato site enable <site>` on the target; point the domains' DNS (or
   the ingress) at the target (at fleet scale the router's map instead, with
   no DNS change: [fleet.md](fleet.md), decision 2); the custom domains' certificates are issued
   there on demand as for any new domain.
6. `trovato site moved <site>` on the source: every request on its domains
   answers `503` "this site is moving" until DNS has turned over.
7. After a grace period, `trovato site delete <site>` on the source removes
   every site data row of the Inventory and the site's file prefix.

**Version rule.** Export and import run the same kernel version, the same
newest migration and the same plugin versions; otherwise the import refuses
and names both. To move between versions, upgrade the source install first
(Jeremy's ruling of 2026-12-12: upgrade heavily tested, and often). An
importer that migrates an older export forward is not planned: it would have
to replay data migrations on rows outside a database.

**Not the same as config import.** `trovato config import --site` (BG43a,
and BG43b's two copies) starts a hosted site from a single site's configuration: copy
semantics, a single site's definitions written into a hosted site, ids remapped when two
sites load one directory. It stays, for new sites and single site moves onto the
network. A move keeps every id and refuses a collision; it never remaps.

## Background fairness

The rule: in `host` mode nothing one site puts into background work (queued
jobs, timers, mail, text messages, imports, its plugins' `tap_cron` time) may
delay another site's background work beyond a stated bound. A resource either
takes turns across sites or needs none; each is below.

**How a claim takes turns.** `crates/kernel/src/background_fair.rs`
(`fair_claim!`). A claim visits the sites that have ready rows in rotation and
takes at most the per site cap of each site's rows, then a second claim fills
what the visited sites could not, so one site with work uses every slot. Where
the rotation stands is one row per resource in `background_turn`
(`queue:{plugin}:{queue}`, `timers`, `mail`, `message`), read and advanced in
the claim's own statement, so every server sees it and a claim costs no extra
statement. Sites are found by a loose index scan, one probe per site, never a
read of a site's backlog (EXPLAIN in the pull request). Within a site the order
is today's. `MATERIALIZED` and `LIMIT $4` keep the B371 guard: a claim of N takes
at most N rows. A single site (`default` and `header` mode) never calls any of it
and runs the claims it always ran.

**The bound.** With every site's ready rows served in rotation, a site with a
ready row waits at most as many claims as there are sites with ready rows
(divided by the sites one claim visits: `ceil(limit / cap)`), whatever any other
site has queued.

| Resource | Claim | Turn taking |
|---|---|---|
| Plugin queue | `QUEUE_CLAIM_FAIR_SQL` | sites in rotation, cap per site per claim (default 2 of the queue's 4) |
| Plugin timers | `CLAIM_FAIR_SQL` (`timer/mod.rs`) | the same; a timer carries the site that set it and fires under its scope |
| Mail | `MAIL_CLAIM_FAIR_SQL` | the same, per lane and priority inside a site |
| Text messages | `MESSAGE_CLAIM_FAIR_SQL` | the same |
| Imports | `import::job::claim` | the next site after the one served last, in site order, then its oldest job; one import runs per site already; a single site and the main site keep oldest first |
| `tap_cron` | `cron/tap_turns.rs` | each site on its own scope inside `SITE_BUDGET` (30 s); the tick starts no site after `TICK_BUDGET` (120 s); the sites skipped, then those cut off, go first on the next tick (kept in Redis, `cron:tap_cron_resume`); `tap_cron:TIMEOUT` (150 s) stays as the last guard |

How `tap_cron` ran on `main`: once for the install, to every plugin enabled
network wide, with the background principal and no site scope, under one
timeout. It still does outside `host` mode. In `host` mode each site's tick
dispatches only the plugins that site runs (`site_plugins::active_here`), on the
site's own scope; the main site runs with `network_host` set. A plugin
that kept install wide state in `tap_cron` therefore runs once per site that
runs it; that is the V27 change.

A site skipped by one tick runs first in the next, so every site runs at least
once in two ticks, provided the sites a tick skips fit in the next: with the
defaults four sites that use their whole budget fill a tick.

**The per site cap.** `QUEUE_SITE_CONCURRENCY_CAP` (default 2, at least 1). A
claim of the queue's width of 4 visits two sites and takes two rows of each; when
only one site has work it takes all four. A claim of width 2 gives each of two
sites one row: the cap never exceeds the width less one, so no site holds every
slot of a claim while another has ready rows. The cap bounds one claim, not the
work already running on other servers. The default is half the queue's cap: in
the scenario below at 2 site B is served by the first claim at width 4, and a
flooding site still fills half of every claim. A cap of 1 was not measured
separately; the default is a choice, and the key is the knob.

**Measured** (`crates/kernel/tests/background_fairness_test.rs`, scenario in
`crates/kernel-test-common/src/background_flood.rs`, reusable by the capacity
load test BG64). Site A queues 50,000 plugin queue rows, 5,000 timers, 2,000
account mails and 2,000 text messages; site B queues one of each, its mail a
password reset, all newer. Counted in claims, never time:

| | before (oldest first) | after |
|---|---|---|
| Queue, claims of 1 | B's row is claim 50,001 | claim 2 |
| Queue, claims of 4 | claim 12,501 | claim 1 |
| Timers, claims of 1 / 4 | claim 5,001 / 1,251 | claim 2 / 1 |
| Mail, claims of 1 | claim 2,001 | claim 2 |
| Messages, claims of 1 | claim 2,001 | claim 2 |
| Imports, A with three queued | B after A's three | B after A's first |

**Exports** (`services/data_export.rs`) take turns across sites the same way, one job
per claim, in site order after the site served last.

**Left as they were, and why.** `file/service.rs` (erasure retry, 64 oldest),
`gather/field_index.rs` (one build or drop request per field index, bounded by
the declared gathers), `group/flows.rs` (invitation expiry) and
`tools/proposals.rs` (expired proposals): sweeps of rows already due that run no
plugin code, are bounded per pass and have no per site queue to flood.

**Stated limit.** `scheduled_timer` stays unique per `(owner, name)` install wide
this release, because the previous release's `ON CONFLICT (owner, name)` needs
it (expand then contract). A second site setting a timer of a name another site
holds is refused (`ERR_TIMER_INVALID`) rather than replacing it; the key becomes
`(tenant_id, owner, name)` in a later release.

## Noisy neighbours

The second test, beside "can it move": can one site's load degrade another?
The operator's install is shared by design, so every shared resource needs a
budget per site or a reason it does not.

| Shared resource | file and symbol | Budget per site | Part |
|---|---|---|---|
| Cron cycle and lock, kernel cron tasks | `cron/mod.rs` `CronService` | one cycle for all: each kernel task is install wide and bounded by `CRON_TASK_TIMEOUT_SECS`; no site's data decides how long it runs | - |
| Job claims | `plugin_queue`, `cron/mod.rs` `claim_queue_fair` | turns across sites, at most `QUEUE_SITE_CONCURRENCY_CAP` (2) rows of a site in a claim while another site has ready rows | - |
| Plugin timers, `tap_cron`, mail, messages, imports | `timer/mod.rs`, `cron/mod.rs`, `services/mail_worker.rs`, `services/message.rs`, `import/job.rs` | turns across sites; `tap_cron` a time budget per site (see "Background fairness") | - |
| Rate limits | `middleware/rate_limit.rs` `check_rate_limit`, Redis `rate:site:<site>` and `rate:site_writes:<site>` | 30,000 requests and 1,200 writes a minute per site by default (`rate_limit.site`, `rate_limit.site_writes`), the operator's own per site with `trovato site limits`; the per IP and per user buckets unchanged; every refusal counted per site (`services/limit_events.rs`) | built (BG66a, BG66c) |
| Redirect cache and exact alias cache | `services/redirect.rs` `RedirectCache`, `middleware/path_alias.rs` `EXACT_ALIASES` | one 10,000 entry cap each, of which a site, the network host included, holds at most its share, a fifth by default (`cache/site_share.rs`), install wide and per site with `trovato site limits`; every skipped insert counted per site | built (BG66a, BG66c) |
| The other in process caches | `permissions.rs` `user_cache`, `content/item_service.rs` (items, field access), `gather/` (queries, categories, distinct values, outbound aliases), `content/type_registry.rs`, `menu/navigation.rs`, `routes/front.rs` | none: each is keyed by what a site owns (its accounts, items, types, fields, gathers, menus, one front page), which no flood of requests creates and which grows only through the site's write budget. Distinct values are keyed by the access rule too, which can name the viewer (one who may see their own drafts), so they grow with a site's signed in readers, and their 500 entries are shared by every site: a full cache costs a repeated query, never a wrong answer | - |
| Shared page cache | `cache/page.rs` (Redis) | keyed by site and path, stores only pages that exist, bounded by Redis's own memory policy rather than a count | - |
| Router rebuild on a gather save | `routes/live.rs` `LiveRoutes::rebuild` | builds the saving site's router only; a shared gather, a plugin's routes or a vocabulary owner still build every one | built (BG66a) |
| Cache generations | `cache/generation.rs` `CacheKind::bump` | a write clears a kind for every site | S24 (BG62) |
| Plugin snapshot reload | `plugin/site_plugins.rs` (every minute, whole) | whole reread per server | S25 |
| AI spend | `ai_usage_log`, by `tenant_id` (B607) | the site's own budget, provider and key | done |
| Mail and messages | `MAIL_*`, `MESSAGE_*` limits | per site limits exist | - |
| Static index builds | one bundle (V16) | to be per site | S12 (BG70) |
| Database pool | `DATABASE_MAX_CONNECTIONS` | none | measured by BG64; a site on its own database is BG63, after 1.0 |

### One site cannot starve another on the request path (BG66a)

The rule: in `host` mode nothing one site does through ordinary requests
(reads, writes, saves of its own definitions) degrades another site beyond
what the shared hardware itself costs.

**A budget per site.** Every request a site's own host answers, but a static
file (bounded per IP by the `static` bucket) and a probe, counts in the site's
request budget; every write (any method but `GET`, `HEAD` and `OPTIONS`) in
its write budget as well. The count is in Redis, so it holds across servers,
and it is taken in the same script as the per IP bucket: no extra round trip,
no SQL. The per IP bucket is counted first, and a request it refuses does not
count against the site, so one address over its own limit cannot spend its
site's budget for every other visitor. A site over its budget gets the
ordinary `429` with `Retry-After` on its own host; no other site's counter
moves. The defaults, 30,000 requests a minute (500 a second, five times an
estimated 100 page views a second of a site at the top of a large news
aggregator) and 1,200 writes a minute (20 a second, sustained, far above a busy
site's comments, sign ins, form posts and search beacons), are meant never to
be met by a busy real site, only by a flood; an operator sets them install wide as `rate_limit.site` and
`rate_limit.site_writes` (or `TROVATO_RATE_LIMIT_SITE` and
`TROVATO_RATE_LIMIT_SITE_WRITES`), and per site with `trovato site limits`,
stored in `tenant.data` and read into every server's tenant directory on the
bump the command sends (within a second; within the directory's minute refresh
on a server that missed the bump). The network host and a single site have no
site budget.

The per IP bucket stays the client's own across every host, as it was: an
address that floods one site spends that address's allowance, and its next
request to any host is refused once the allowance is gone, whatever the
other site's budget. What the site budget adds is that a flood from many
addresses at one site stops at that site's budget, and that no request to
one site moves another site's counter. Visitors sharing an address (one
office behind one NAT) share its allowance on every host, as before.

**A share of each cache per site.** The redirect cache and the exact alias
cache are keyed by site and path and capped at 10,000 entries for the whole
install. Each site now holds at most its share of the cap, a fifth by
default; a site at its share caches nothing more until its own entries expire (the redirect cache sweeps
expired entries at most once a second for a site at its share), so a flood of
distinct paths costs the flooding site its own cache misses and nobody else
anything. It takes five sites flooding at once to fill the cap at the
default share. The network host has a share like any site since BG66c: its
key is the network's own tenant, and before, a flood of distinct paths on the
network host filled the whole cap, which no share then protected. A single
site (no site in the key) keeps the whole cap, with the same eviction as
before, so its hit rate and memory do not change. Chosen over a
cache per active site under a global cap: one cache keeps memory at the cap
whatever the number of sites, and a share keeps a busy site's entries rather
than evicting them; the price is that a site whose working set outgrows a
fifth of the cap caches only part of it, each miss costing the one indexed
lookup it cost before the cache. Measured on the redirect cache with the two
site test below: with no share the quiet site's hit rate fell from 0.80 to
0.46 beside the flood; with the share it stays at 0.80.

What a share bounds is one flooding site, not the cap itself: a flood takes
at most a fifth at the default share, so the other sites keep at least four
fifths whatever one site does. A share is a bound, not a reservation: a site
given a larger share (up to the whole cap, `--cache-share 100`) can take that
much, and the other sites then have that much less room. The cap is still one cap. When the other sites' own working sets
already hold more than four fifths of it (many sites, each well below its
share), a flood's fifth takes places they would otherwise have used: the
redirect cache then caches no new path for anyone until entries expire
(within 60 seconds), and the alias cache admits a new entry only over a
less often used one (moka's frequency based admission, which keeps entries
read more than once ahead of a flood's paths read once). Each such miss
costs the one indexed lookup it cost before the cache, not a refusal. A
redirect cache full of live entries is swept for expired ones at most once a
second, so a flood of distinct paths against it never makes each request a
pass over the whole cache. When that many sites are active on one server
the cap is the setting to raise; a share sized to the number of active sites
is left for when a measurement shows the cap too small.

**The share is a setting (BG66c).** A share is a percentage of the cap, from
1 to 100: install wide from `TROVATO_RATE_LIMIT_SITE_CACHE_SHARE` (read at
start, and it wins) or the `rate_limit.site_cache_share` setting (`trovato
site limits --default-cache-share`), else 20; per site, the network's own
included under its machine name `default`, as `cache_share` in the site's
`tenant.data.rate_limit` beside its budgets (`trovato site limits <site>
--cache-share`). The tenant directory reads all three on each reload, the
bump a change sends or its minute timer, and publishes them to the caches
(`cache::site_share::installed`): live within a second, as a changed budget
is, with no restart. A share is at least one entry and at most the cap. A
cache reads the policy only when it stores an entry, never on a hit. Lowering
a share evicts nothing: a site over its new share caches nothing more until
enough of its entries expire, the same rule as a site at its share, and no
pass over the cache is needed to apply it.

**Limit events are counted, not logged (BG66c).** A network administrator
needs to know which sites keep meeting their limits, and the events happen
most exactly when a site is flooded, so the counting cannot add load. Five
kinds are counted per site (`services/limit_events.rs`): a request refused by
the site's request budget, a write by its write budget, a request refused by
the per IP bucket on the site's host (the network's own on the network
host), and an insert the redirect or the alias cache skipped at the site's
share. On the request path an event is one atomic add to an in-process slot
(made on the site's first event of the hour) and one to the install wide Prometheus
counter `trovato_site_limit_events_total{kind, cache}`, which carries no site
label so its series stay five whatever the number of sites. No SQL, no Redis
round trip, no log line per event: a log line per refusal would turn a flood
of requests into a flood of log writes on the same servers. An event of a kind
for a site writes one `warn` line naming the site, the kind and its limit
when that site wrote none for the kind in the 15 minutes before, so a flood
of 10,000 refusals writes one line per site and kind every 15 minutes. Once a
minute each server moves its counts into Redis in one pipeline: `HINCRBY
limit_events:<hour> <site>:<kind> <n>`, one hash per hour, each count in the
hour it happened in (the slots are kept per hour, so a flush just after the
hour turns, or after Redis was away for hours, puts nothing in the wrong
hour), and each hash expiring nine days after its hour began. Every server
adds into the same hash, so the counts add up across servers and survive a
restart; a failed flush keeps them for the next. Delivery is at least once: a
flush whose reply is lost after Redis applied it is written again by the
next, so such a minute counts twice. Chosen over losing the counts on every
Redis timeout, or a batch id checked in Redis on every flush; the report is
for finding the sites that keep meeting a limit, which a rare doubled minute
does not change. A slot is forgotten once it is empty and its site's last
warning for the kind is 15 minutes old, so a site with no events holds no
memory. A single site counts nothing.

The report (`services/limit_report.rs`, `/admin/network/limits` and `trovato
site limits --report`) reads the last 168 hourly hashes in one pipeline and
lists every site with an event, sorted by its events in the last 24 hours,
with each kind over the hour in progress, the last 24 hours and the last
seven days, the limits it has now, its cache fill on the server drawing the
page, and the command that changes them; a site with events in at least 20 of
the last 24 hours is marked always triggering. Names and limits come from the
tenant directory in memory. Chosen over a table of events: a row per event
is a write per refusal on the shared database, the load the counting must
not add; over a Redis increment per event: a round trip on every refused
request, which a flood multiplies. The price is up to a minute's delay before
an event shows in the report, and a server that stops losing its last
minute's counts.

**A gather save rebuilds its own site's router.** The live routes keep a
fingerprint of what every router holds (the shared gathers, the plugins' menu
entries, the vocabulary owners) and one of each site's own gathers. A change
to one site's gathers builds that site's router and keeps every other one; a
change to anything every router holds builds them all, and a single site has
one router, rebuilt as before. A site saving its gathers in a loop pays only
for its own router and its own feed plan (`RouteBuildCounts` counts each
build); every save still hashes every gather to find what changed, a pass
that serializes each definition and builds nothing. A save also keeps
in memory the timestamps and plugin it stored, so the reload its own bump
starts reads back the same gather and builds nothing again; before, every
save built every router twice, once for the save and once for the reload.

**Measured.** `crates/kernel/tests/site_noisy_neighbour_test.rs`,
`a_quiet_site_beside_a_flood_keeps_its_hit_rate_and_latency`: two sites, one
flooding (20,000 distinct paths through the redirect cache interleaved with
the quiet site's rounds, four concurrent loops of requests for distinct
missing paths on its host, one of them writes, and a gather save every
20 ms), one at ordinary load (a sliding set of 40 paths, eight replaced a
round, and its pages requested in turn). On the Mac Studio, debug build,
three runs:

| Quiet site | Alone | Beside the flood |
|---|---|---|
| Redirect cache hit rate | 0.800 | 0.800 (0.460 with no share) |
| Median page latency | 4.0 to 4.1 ms | 6.5 to 7.0 ms |
| 90th percentile | 7.2 to 11.1 ms | 8.8 to 9.7 ms |

The flood runs in the same process on the same cores, and the latency that
remains is most likely that (the measurement records elapsed time, not CPU
time or lock waits, so this is not profiled). On a CI runner with a second
copy of the test beside it (the flake gate) the medians were 16 to 19 ms
alone and 89 to 95 ms beside the flood, the hit rate 0.800 in both. The
test's bounds: the hit rate within 2 points of alone, the median within ten
times alone plus 100 ms, generous so a loaded runner cannot fail it; every
page of the quiet site answers beside the flood with the status it answers
alone (a refusal or an error fails the test), and the flood's requests are
answered without a server error and its saves made.

## Self contained part plan

Parts S1 to S31, each its own prompt and pull request, each under two hours
of agent work (the six already written as prompts keep their own size).
Every part keeps a single site (`default` and `header` modes) exactly as it
is, adds no statement to the anonymous read path (`performance_test`), and
ships each migration expand only unless it says otherwise. Every part that
makes a table site data adds it to the export list S3 introduces, so the
export (S29) refuses less with each one. "Overlaps" names the in flight or
written work it continues, replaces or must merge beside.

| Part | Goal | Files | Depends on | Size | Overlaps |
|---|---|---|---|---|---|
| S1 | Every account belongs to one tenant: names unique per tenant, sessions per tenant, operators on the network, `import --site` takes `user` records, existing installs split shared accounts (V1, V2, V3) | `models/user.rs`, `import/user.rs`, `session.rs`, migrations | - | landed | is BG56, merged as `8a094275` |
| S2 | The network's implicit roles grant nothing on a site: a network only permission the operator allows a site is granted by the operator to the site's own role (`use ai` is the site owner's to grant since B607), and a test asserts that no network assignment or `is_admin` reaches a site host (V5) | `models/role.rs` (`site_anonymous_permissions`, `implicit_grant_holds_on_site`), `permissions.rs`, a migration seeding the operator allowed grants into each site's implicit roles | S1 | 1 h | builds on BG52b; BG56 decision 5 |
| S3 | The Inventory as code: `tenant_scope` lists every table as site, both or operator with its export key, and a test fails when a migration creates a table no list names; `NETWORK_ONLY_TABLES` and the per site lists derive from it | `tenant_scope.rs`, new test | - | 1 h | - |
| S4 | Catalogue and templates: code seeded definitions recorded with owner, id and SHA-256; template copies recorded with their origin; `create_site` copies the plugin seeded network roles (whose site storage names are already per site) and operator written templates of kinds already keyed per site; `trovato site adopt-template` (V6). Copies of other kinds land with the part that keys them per site | `services/tenant_service.rs` `create_site`, gather, type and format seeding paths, new `trovato site adopt-template`, migration | S3 | landed | BG52c (role grants) |
| S5 | Item types: a site may own a type with a catalogue type's id and its own wins; the no-shadow triggers and `item_type_known`'s network fallback go for sites; copy on write on a site's first edit; `narrow_to_site` stores the site's own instead of skipping "inherited"; network written types become templates; the main site's edit of a catalogue type writes the main site's own copy (V7) | migration replacing `site_item_type_no_shadow`, `content/type_registry.rs`, `models/item_type.rs`, `config_storage/yaml.rs` | S4 | landed | BG4l's "Left for later"; unblocks KernelTrap's `blog` name |
| S6 | Text formats, the same way, with the main site's edit writing its own copy (V8) | migration replacing `site_text_format_no_shadow`, `content/text_format.rs` | S4 | 1 h | - |
| S7 | Gathers keyed per site: `gather_query` holds the catalogue and `site_gather_query` every site's own, keyed `(tenant_id, query_id)`; a site's gather may take a catalogue gather's id; operator written gathers serve only on the main site and are templates for new sites; the registry keyed `(site, id)`; the main site's edit of a catalogue gather writes its own copy (V9, V10). Tiles became each site's own when BG15 moved them to placements | migration, `gather/store.rs`, `gather/registry.rs`, `gather/gather_service.rs`, `routes/live.rs`, `services/catalogue_split.rs`, `services/site_templates.rs`, `config_storage/*` | S4 | landed | builds on BG55 and BG66a's router rebuild |
| S8 | Categories per site: `category` keyed `(tenant_id, id)`; each existing site gets its own copy of every network category it could use, which its tags name already; `create_site` copies the `tags`, `topics` and `stages` categories into each new site; `sql_filter_shared` removed (V11) | migration, `models/category.rs`, `content/tag_kind.rs`, `content/owned_vocabulary.rs`, `gather/category_service.rs`, `config_storage/*`, `host/sql_scope.rs`, `services/site_templates.rs` | S4 | landed | - |
| S9 | Stages per site: the `live` stage stays the kernel's constant; every other stage is one site's; `sql_filter_tag` removed (V12). See "What S9 built" | migration, `models/stage.rs`, `tenant_scope.rs`, stage publish paths | S8 | landed | BG11 stage parts (merge beside) |
| S10 | Group types are site data: network group types become templates, `group/service.rs` stops reading `tenant_id IS NULL`, the site owner administers them (V13) | migration, `group/service.rs`, `group_type_no_shadow` | S5 | 1.5 h | BG65 (owner administers group types), BG52c (group types from a site's own types) |
| S11 | Search field configurations and display lenses keyed by site and type (V14, V15); `config import --site` takes both | migrations, `display/store.rs`, search config readers, `config_storage/site.rs` | S5 | landed | the static index per site (S12) |
| S12 | Each site's own static search index (V16) | as its prompt says | S11 | written prompt | is BG70 |
| S13 | Votes: `vote_kind` per site, `vote`, `vote_aggregate`, `vote_reaction_count` name their site, taken from the item or comment they target (V17) | migration, `votes/` | S4 | 1 h | - |
| S14 | Languages and translations per site: a site's language set, `locale_string` and `config_translation` declared per site, `LanguageSet` per site (V18) | migration, `models/language.rs`, `middleware/language.rs`, `services/locale.rs`, `trovato_locale` and `trovato_config_translation` manifests | S4, S20 | under 2 h | - |
| S15 | Settings without a network fallback: a site's settings are its own rows, copied at creation; registration and comment settings per site; a plugin variable a site has not set reads the plugin's default, not the network's row; the gather page size (`site_items_per_page`) cached per site (V19) | `models/site_config.rs` `get_for_tenant`, `routes/auth.rs`, `models/comment.rs`, `host/variables.rs`, `gather/gather_service.rs` | S4 | 1.5 h | continues BG52a |
| S16 | Every file under its site's prefix: import paths, derivatives, `public_path`, the URI kept by config export, unmanaged files on the main site only (V20, V21, V22) | `import/file.rs`, `services/image_style.rs`, `routes/file.rs`, `config_storage/direct.rs`, migration | S3 | 1.5 h | BG60 (public uploads without references) |
| S17 | `trovato files relocate --site` for existing files (V23) | new CLI, `file/service.rs` | S16 | 1.5 h | the hosted moves' imported files |
| S18 | A site's child theme stored as its data: `site_theme`, files under `{site}/theme/`, load checks, `trovato site theme load` and `export` (V24) | migration, `theme/`, new CLI | S16 | under 2 h | the child theme lines BG30d, BG31c to BG35c, TV3c |
| S19 | Rendering a site's child theme with its own Tera instance and serving its assets on its host only (V24) | `theme/engine.rs`, `routes/static_files.rs`, `theme/sheet.rs` | S18 | under 2 h | - |
| S20 | Raw plugin SQL scoped per site (V25) | as its prompt says | BG54a | written prompt | is BG54b |
| S21 | Plugin tables that hold site data declared per site: `oauth_client`, `webhook`, `webhook_delivery`, `image_style`, `doc_ingest_mapping`, `item_embed_status` and `item_embed_state` (with a backfill by item), `external_identity`, `audit_log` (V26) | those plugins' manifests and migrations | S20 | under 2 h | BG54a's "Left for later" |
| S22 | Plugin timers and `tap_cron` per site, and background fairness per site (V27) | as its prompt says | - | landed | is BG66b |
| S23 | Request path fairness per site | as its prompt says | - | written prompt | is BG66a |
| S24 | Cache invalidation per site | as its prompt says | - | written prompt | is BG62 |
| S25 | Startup registries filtered per site, and the plugin snapshot reloaded by change rather than whole every minute; the API description built and served per site from the routes that site serves (V28) | `plugin/permission_registry.rs`, `assistant/registry.rs`, `content/page_builder_components.rs`, `tools/plugin.rs`, `plugin/admin_nav_registry.rs`, `content/record_type.rs`, `theme/engine.rs`, `plugin/site_plugins.rs`, `state.rs` `openapi`, `routes/api_v1.rs` | - | 1.5 h | replaces BG50's list; beside BG68 (merged); the per site route choice of BG53 (merged) decides which plugin route the description lists |
| S26 | Logs and usage per site: `audit_log`, `tool_invocation` name their site (`ai_usage_log` and AI budgets per site are done, B607); a site's owner reads its own audit trail; `erased_account` records the erased account's tenant (V29, V3) | migrations, `trovato_audit_log`, `services/ai_token_budget.rs`, `tenant_scope.rs` | S1 | landed | is BG57s26: see "What S26 built" |
| S27 | Links, origins and account secrets per site: the form action origin per site; passkeys as BG40 decides, rewritten for accounts per site (mail links landed with BG56); each account's recovery code hashes keyed by a random per account key stored sealed, so a move can carry them (V30, V31) | `content/filter.rs`, `services/totp.rs`, `models/user_recovery_code.rs`, a migration (existing codes keep verifying under the install key until the account next makes codes), with BG40 | S1 | 1.5 h | BG40 (its prompt assumes network wide accounts); BG39's mail links landed with BG56 |
| S28 | Read only window and the site's end: `trovato site freeze` (close to new work, drain queued and running jobs, due timers and outboxes, expire members' data exports, then pause), `thaw`, `moved`, `delete` (V32) | `middleware/tenant.rs` (beside `refuse_on_disabled_site`), `services/tenant_service.rs`, `main.rs`, cron and queue pause | S3 | under 2 h | BG58 decisions 6 and 7 |
| S29 | `trovato site export`: manifest (with the effective plugin set and `GATHER_MAX_PAGE_SIZE`), rows in Inventory order, files, plugin rows, theme, resealed secrets and recovery code keys; refuses a table not yet per site (V31, V32) | new `site_move` module, `main.rs` | S1, S3, S16, S27, S28 | under 2 h | BG58 decisions 1 to 3 |
| S30 | `trovato site import`: manifest checks (versions, effective plugin set, catalogue hashes, page size cap), collisions per unique key with `tenant_id`, the theme's load checks, an empty target prefix and exclusive creates, one transaction, created disabled, verified (V32) | `site_move`, `main.rs` | S29 | under 2 h | BG58 decisions 3 to 5 |
| S31 | A site moved between two installs in CI with different `ENCRYPTION_KEY`s: a test site with items in two languages, comments and votes on both, accounts with passwords, a passkey, TOTP and unused recovery codes, roles, groups, gathers, menus, aliases, redirects, files, a plugin's per site rows and a child theme; frozen (with a queued job that drains), exported from install A, imported into install B (two databases, two Redis prefixes, two file roots; B already holds another site with the same category ids), enabled; sampled pages match byte for byte but for per request values; on B an account signs in with its old password, its TOTP code and an old recovery code; files serve with the same checksums; gathers return the same rows; then A marks the site moved (its hosts answer the moving page) and deletes it, leaving no row or object of it; the other site on each install is untouched throughout | new integration test, `ci.yml` if it needs its own job | every part above | under 2 h | BG58 decision 8 |

**Size.** 31 parts: 25 new prompts of about 42 hours of agent work in all,
each estimated under two hours (S2 to S11, S13 to S19, S21, S25 to S31), and
six written prompts sized and scoped by their own text: BG56 (landed), BG70,
BG54b, BG66b, BG66a and BG62. BG52a, BG52b, BG53, BG54a, BG55 and BG68 are
merged and each part above that builds on one says so. BG58 as written is one prompt for
S28 to S31, more than two hours; it is replaced by those four parts.

**Order.** S1, S4, S5 and S26 have landed. S2, S3, S20, S22, S23, S24, S25 and S27 can start now. S4 opens the
definitions (S5 to S15). S16 opens files and the look (S17 to S19). The move
(S28 to S30) can be built as soon as S3, S16, S27 and S28 land: until the
other parts land, the export names the site data it cannot yet read and
refuses. S31 is last.

**What else this touches.** BG69 (site as the word for a hosted site everywhere) runs
after these parts or renames every prompt still unrun when it lands. BG64
(capacity load test) waits on S31 and BG66b. Moving sites between many
installs at scale (the registry, routing, placement, rebalancing and fleet
upgrades) is [fleet.md](fleet.md), whose parts F13 to F15 and F20 wait on
S28 to S31. BG63 (a site on its own
database) stays after 1.0; the export and import here are the step it
would reuse.

## What S3 built

`crates/kernel/src/tenant_scope/inventory.rs` holds the `### Tables` table as code: `TABLES` names every table a kernel or in tree plugin migration creates with its kind (`Site`, `Both`, `Operator`, `Fixture`), its export key, its violation and which hand kept list it is in, and `EXPORT_ORDER` lists the 105 site and both tables parents first. Counts: 85 site, 20 both, 18 operator, 9 fixture. One correction: `item_embed_state` was missing here (the design counted 82 site). `item.current_revision_id` and `item_revision.item_id` reference each other, so the order writes `item` first and `DEFERRED_REFERENCES` names that one edge.

The guard is a unit test that scans every `CREATE TABLE` in `crates/kernel/migrations/` and `plugins/*/migrations/` (minus tables a later migration drops, renames followed). It needs no database, so it covers `item_embeddings` and the plugins whose migrations a scratch `trovato migrate` does not run. It fails naming each table the registry lacks or names without a migration. `PER_SITE_TABLES`, `SITE_TAGGED_TABLES`, `PLUGIN_SITE_TABLES`, `KERNEL_WRITTEN_TABLES` and `NETWORK_ONLY_TABLES` stay constants (the callers use them as slices); a test checks each against the registry flags, so none can drift. Deriving them is left for the part that makes a table per site and changes its list.

## What S16 built

On a `host` mode install every file a site writes is under the site's prefix, the site's id in simple form, and still serves at the address its content names. V20, V21 and V22 are closed; V23 (files placed before S16) is S17's.

- **`file_managed.public_path`** (migrations `20261231171447` and `20261231181104`, expand only): the `/files/...` address a file is served at when it differs from its storage key, `NULL` for every file before. A unique index on `(tenant_id, public_path)` where set. The Inventory entry keeps its export key (`tenant_id` and the prefix); its violation is now V23.
- **Imports.** A site's `file` record is read from `{site}/{record.path}`, where the port copies it, stored with that URI, and given `/files/{record.path}` as its public path. A record whose file was imported before S16 at `local://{record.path}` keeps that URI until S17. A site's record may not name its `styles/` or `site-static/` tree, and two files of one site may not share an address. The network's records and a single site's keep the record's path as the key.
- **References.** An item's `/files/...` address finds the item's site's file by storage key or by public path: the save gives the file its media item (`media::adopt_files`), the reference index records the use (`references::write`), and `references::names_file` reads a revision as naming it either way, and a write that names a file either way is held to the file access check before it is saved (`ItemService::authorize_new_file_references`).
- **Serving.** `ItemService::file_access_at` reads the file a `/files/{path}` request names in one statement: the file stored at `local://{path}`, or the request's site's file whose public path is `/files/{path}`, the second first. So the plain route and the image style route run the statements they did. A path with no row is served on the network host only in `host` mode; a site's host answers 404.
- **Derivatives.** On a `host` mode install `placed_derivative_uri` writes `{site}/styles/<style>.<version>/<rest>` for an original under a site's prefix, and `styles/...` as before for one under none; elsewhere every derivative is under `styles/`, whatever an original's first directory looks like, and the `/files/` route refuses `{site}/styles/...` in `host` mode only. Replacing or deleting an original (the file service, an import's `delete` record, a queued erasure) removes its derivatives in both places, so the ones made before S16 go with it and a file stored at the same key later is never served one made of the old bytes. The stale version sweep lists one tree a cron run, the network's or a site's, each in its turn: a listing is a call to the file store, and one for every site every minute made each run slower with every site. The turn is the `derivative_sweep` row of `background_turn`, moved before the tree is read, so all servers share it and a tree that fails or runs out of time does not keep it.
- **Config export and import.** A `file` entity carries `uri` and `public_path`. `config import --site` stores a new file at the carried URI, its site prefix replaced by the importing site's, unless a row, a queued erasure or any object already holds that URI; then it gets a new URI, as before. The URI is reserved (an advisory lock) from the check to the row, so two imports never share one object and a failed import removes only what it wrote. The file answers at the address the exported content names it by: its public path, or else its exported key's, so a restore into another site keeps every `/files/...` URL its pages hold, unless another file of the site answers there. A file already stored keeps its own. Outside a site scope the import generates paths as before.

**Where this differs from the text above.** The prefix is a `host` mode rule. Imports follow it (`file::prefix::site_prefix`), but uploads already prefixed every site but the network in any mode, and a config import's kept URI follows the upload's rule, so a `header` mode site's config files are under its prefix as its uploads always were. Derivatives are placed under a prefix in `host` mode only, so a single site's directory named like a site id is an ordinary directory. S3's registry is per table, not per column, so "registering the column" is the entry's comment and its violation, and a unit test that the migration adding `public_path` exists.

## What S4 built

V6 is closed: a new site starts with its own copies of the network's ordinary roles, an operator gives an existing site any of them, and the install records which definitions came with the code and which of them an operator edited. Copying item types, text formats, gathers, categories and group types waits for the parts that key each per site (S5 to S10).

- **The catalogue.** `catalogue_definition` (operator) holds one row for each item type, gather and text format the kernel or a plugin ships: its owner (`kernel` or the plugin's name), kind, id and the SHA-256 of its canonical JSON (`crate::canonical`, the helper the stage review's fingerprint already used, now shared). The hashes ship with the code, one generated file per owner under `crates/kernel/catalogue/`, never taken from the database: `catalogue_shipped_test` installs a scratch database with every plugin `ci-build-plugins.sh` builds but the fixtures, hashes each network definition (every column but its timestamps) and fails naming `UPDATE_CATALOGUE=1 cargo test -p trovato-kernel --test catalogue_shipped_test` when a file is out of date. Every start writes the kernel's and the enabled plugins' hashes in one statement; a page request reads none of it. `trovato site catalogue` reports each as `shipped`, `edited` or `missing`. An edit is reported, never overwritten here; a plugin's item type is still declared again by the plugin at each start, as before this part, which this part does not change. `goose`, which `ci-build-plugins.sh` does not build, has no file.
- **Templates.** `create_site` copies, in its transaction and through `site_roles::create_role_counted_in` and `refuse_grants`, every network role that is not implicit and not an administrator role, holding the permissions a site role may hold of it but the site chosen AI ones (`SITE_CHOSEN_PERMISSIONS`, which only the site's owner gives and `--replace` never takes away); a role left with none is not copied, and a name the site already has keeps the site's own role. Each copy is given to nobody and records its origin in `template_origin` (site): the kind, the template's id (the role's machine name), its hash then and the copy's role id. Deleting the site or the copy deletes the row. `trovato site adopt-template <site> role <id> [--replace]` does the same for an existing site; a second run changes nothing, and `--replace` puts the template's permissions on the site's role, printing what it added and removed, with the usual role events and a permissions cache bump. A later part adds a kind in one module, `services::site_templates`: a variant of `TemplateKind` and its arms, which the compiler asks for. Adoption takes the site's role label lock, so it and the site's role screens never name a role at once; a copy takes a label no role of the site has, and a replacement that changes no permission records no origin either. A start also drops the catalogue rows of an owner that ships nothing any more.
- **Measured against the text above.** Four plugin seeded roles are copied, not five: `oauth_admin` holds only `administer oauth clients`, which no site role may hold. `goose` seeds `goose_operator` and `goose_viewer`, copied where it is enabled; it is not built in CI, so it ships no catalogue file, nor does `trovato_block_editor`. The kernel ships 15 definitions (8 gathers, the `page`, `comment` and `menu_link` types, 4 text formats). A plugin's item type has its label, description and declared fields written again from its declaration at every start, as before this part: the catalogue then reports it `shipped` again.

## What S5 built

V7 is closed: every site has its own item types. A site changes any type it uses, those the kernel and the plugins ship included, and neither another site nor the main site is touched; what the main site writes or changes reaches no other site.

- **Two tables, one rule.** `item_type` holds the catalogue (what the code ships) and the main site's templates, which its column `template` marks. `site_item_type` holds every site's own types and now their kind, the main site's copies of catalogue types included. A site reads its own type of a name, else the catalogue's, and the main site its templates too. The rule is written once in SQL, `item_type_of(tenant, type)` for one name and `item_types_of(tenant)` for all, and once in Rust, `models/item_type.rs`. A statement over items joins `JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE`: both functions are plain SQL the planner puts into the calling statement, so the join is two primary key lookups for each item. A view with the same `UNION ALL` was tried first and not kept: the planner cannot look one name up in it for each item of a join, and reads the whole view.
- **Copy on write.** The first change a site makes to a type it has no own row of copies the shipped one (`ItemType::open_for_write`), in the same transaction as the change. It locks the shipped row `FOR SHARE`, so a plugin's declaration waits for it and no other site's item or first change does; two first changes on one site take turns at the copy. Whoever writes both tables, or has a trigger check one against the other, locks in one order: the advisory locks (96, 2) and (96, 1), the row of `item_type`, then the sites' rows. A change, a restore and a deletion of a site's type, a template a site takes, a plugin's declaration and the first start all do. The catalogue's row stays as shipped. A save that changes nothing leaves no copy. The copy keeps the type's kind (content, comment, tag, menu link, media, tile, translation), and a trigger refuses to change it.
- **Back as shipped.** `/admin/structure/types/{type}/restore` and the tool `content_type_restore` delete the copy, after a page that says what goes. A type with items may be put back; items keep the values of a field that goes. A type no catalogue type covers is the site's alone, and is still not deleted while it has items. The main site cannot delete a shipped type (`ItemType::delete` refuses): it would go from every site and come back at the next start.
- **Plugins.** A plugin's declaration is merged at each start (`content/declared.rs`) into the catalogue's row and into each site's copy: a field a plugin adds reaches a site that changed the type, beside its changes. A plugin that declares a type under a name the main site had written makes the type the catalogue's, and the main site keeps its own as a copy. So does each site whose copy of that template nobody changed (its hash is still the one `template_origin` recorded), so the plugin's fields reach it; a copy a site changed is the site's alone from then on. A lens preset a plugin ships is judged by the shipped type, not by the main site's copy. A plugin's raw SQL that reads `item_type` is answered with the request's site's types (`host::sql_scope::read_types_of`).
- **Templates.** A type the main site writes is a template (`TemplateKind::ItemType`). A new site gets a copy of each when it is created; `trovato site adopt-template <site> item_type <type> [--replace]` gives an existing site one. Both record the origin in `template_origin`. A copied role grants nothing over a field the site's own type does not have.
- **The first start.** Which rows of `item_type` are shipped, changed or an operator's only the kernel can tell, so the migration (`_incompatible_`) marks nothing and the first start divides them once, under a lock and before it answers a request (`services/catalogue_split.rs`): a type as shipped stays, and so does one nobody edited though it is not the very one shipped today (a plugin's older version left another order of fields or a field it no longer declares, which its own record shows, and the page type was installed without the rich text editor up to 0.107.0); a changed one is copied to every site, the main site too, and its row goes back to what is shipped; any other becomes a template, and every existing site gets a copy. No site reads another definition after it than before. `catalogue_split` records that it is done. What is shipped is read from the generated files under `crates/kernel/catalogue/`, which now hold each definition's canonical JSON beside its hash (`catalogue::shipped_definition`), or, for a plugin outside this repository, from what the plugin declares at that start. A type of such a plugin that does not declare it then is left as it is and counts as shipped. Every server that found the division not done before it loaded the types loads them again after it, whichever server did it. A type `trovato config import` wrote on the main site between the migration and that start stays the main site's.
- **What looked a type up by its name alone.** The search vector, the unique values, an item's kind, the deletion of a media file's item, the menu a tile shows, the fields of a translation, the media type an upload gets, the tag index, the static search index, tile rendering, the sitemap, the data export and the anonymous release now read the type of the item's own site. The search vectors of items of types sites had of their own are built again after the first start by a job of the kernel's queue, one type of one site at a time, not in the migration. The exception is a type that limits its long text to see: a search used to leave that text out as it read the vector and no longer does, so those vectors are built within the first start, in its transaction. Replacing a type whole (`adopt-template --replace`, a config import) builds the vectors of its items in the same transaction too, when what a search reads of the type changed.
- **Filter copies and field indexes are the main site's.** `item.filter_values` and the index on a field are one for a type's name (`gather/field_index.rs`), made as the main site's type marks the field and of the kind it has there. A gather uses them on a site only for a field that site's type has of the same kind (`GatherService::served`); any other field it reads from the item, which answers the same and is slower on a large site. Copies and indexes of each site's own would put a part of the item table's trigger and an index on it for every site's field.
- **Caches.** The registry keeps the shared rows once and each site's own by `(site, name)`; a site's change clears that site's entries alone, on every server.
- **A guard.** `definitions_read_by_site_test` reads the source and fails when code reads either table outside a reviewed list, naming the function to use.

**For the next kind.** S6 and S10 do the same for text formats and group types (S7 did for gathers, with every own row in the table keyed by site): an `x_of(tenant, name)` function; a `template` mark; an own table keyed by site; `open_for_write` and `restore` on the model; an arm of `TemplateKind`; a function beside `catalogue_split::item_types` between `begin` and `finish`; and an entry of `KINDS` in the guard. The shipped definitions of text formats are in the catalogue files already.

**What stayed by name.** Search field weights and display lenses applied to a type's name on every site until S11, below. Group types are S10's.

**Measured.** On a database of 100 sites, 30 item types (20 shipped, 5 of them changed by an administrator, 5 the main site wrote, 5 of sites' own) and 100,597 items, on a shared developer machine under load, a debug build: `trovato migrate` took 6.9 s in all; the first start answered after 4.9 s and the second after 3.8 s. The first start wrote 995 copies (5 changed types for 100 sites, 5 templates for the other 99) and changed no item; what each site reads of its types, 2,505 rows, was the same before and after. The item's type is one lookup in `site_item_type_pkey` and one of the 25 rows of `item_type`, which PostgreSQL reads whole because the table fits a page or two and by `item_type_pkey` where sequential scans are off. A page asks no statement more than before.

## What S7 built

V9 and V10 are closed: every site has its own gathers. A site changes any listing it uses, those the kernel and the plugins ship included, and no other site is touched; what the main site writes or changes reaches no other site. Tiles, the other half of V10, were done when BG15 moved them to items and placements, whose machine names are unique within a site; what was left was the import's refusal of a tile name another site holds, which is gone.

- **Two tables.** `gather_query` holds the catalogue, what the code ships, and keeps its key: released plugin migrations write it by id alone. `site_gather_query`, keyed `(tenant_id, query_id)`, holds every gather of every site, the main site included. The main site's own are not kept beside the catalogue, as its item types are in S5: a shared table that holds only what ships is one rule for every site.
- **One rule.** A site is served its own gather of an id, else the catalogue's (`gather::audience::served`, which the registry, the routes and the address checks all use). A site's own replaces the shipped one whole: its page, routes, feeds, tiles, API answers and tools. An address the shipped one has and the copy has not does not answer there. A gather the main site wrote is served on the main site alone.
- **Copy on write.** The first change a site makes to a shipped gather writes the site's own row, the main site's too, and the catalogue's row stays as shipped. A definition equal to the shipped one that an import brings writes no copy.
- **Back as shipped.** `/admin/gather/{id}/restore` and the tool `gather_restore` delete the copy, after a page that says what returns. It is refused, naming the other gather, when one of the site's own has taken an address of the shipped one. A gather no shipped one covers is deleted as before, on that site alone; a shipped one cannot be deleted.
- **One address, one gather.** A save, an import, a restore and an adoption are refused when an address is taken by another gather the site is served; another site's is neither compared nor named. A plugin installed later may ship a gather at an address a site's own has: the site's own keeps it, the shipped one loses that address there, and the log says so.
- **Templates.** "Copy to new sites" on the gather form of the main site marks a template, on for a new gather and off for a changed shipped one. `create_site` copies every template (`TemplateKind::Gather`) and `trovato site adopt-template <site> gather <id> [--replace]` gives one to a site made before. Both record the origin in `template_origin`. A `network_wide` gather and one over a table no site may list are copied to no site.
- **The migration** (`_incompatible_`) stops before it changes anything when two gathers one site is served ask for one address, naming them: until now the shared one won, and a site's own wins from here on. It moves the rows that named a site. Which of the rest were edited, or an operator's, only the kernel knows.
- **The first start** divides those, once, in the same transaction and under the same lock as S5's, before any request and before the gathers are loaded (`catalogue_split::gathers`): a row as shipped stays; a changed one is copied to every site, the main site too, and the row goes back to what ships; an operator's becomes the main site's own and a template, and every existing site gets a copy. A site that has the id keeps its own. No page differs after it. What ships is read from `crates/kernel/catalogue/`. A gather of a plugin outside this repository is left as it is and counts as shipped, and so is a changed one of a plugin that is off and has migrations to run, which would otherwise change the shipped row twice, or of one that is not on disk, where nobody can tell. An id that no plugin of ours ships is an operator's, whatever plugin its row names, unless that one is from outside. The step purges the tag `site` once: a page the release before kept does not name its site, so a site's change would not reach it. Whether a row is as shipped is asked of the parsed definition, so a key an older release left out is no change.
- **Redirects.** `/gather/{id}` redirects to a gather's `canonical_url`. A shared gather had that redirect on the main site alone, so a copy a site was given at the upgrade gets none until the site saves it (`given`): nothing a site had changes.
- **Plugins.** A gather of a plugin the site does not run is hidden there, the site's own copy too, and returns with the plugin. A plugin that removes its gather in a migration leaves the copies, which are the sites' own.
- **Caches.** The registry holds the catalogue once and each site's own, all of them: the cache before it held 1,000, and one that had fallen out answered as missing until the next reload, which a hundred sites with their copies would reach. A change on one site replaces that site's gathers and rebuilds its router on every server, and drops only that site's cached pages. At the edge a page carries the tag `site:<uuid>` beside `site` for this.
- **Configuration.** An export with `--site` holds the gathers a site has of its own; without it, what the main site is served. An import writes the named site's own, or the main site's. Two sites may each have a gather and a tile of one name.
- **A guard.** `gather_query` and `site_gather_query` are an entry of `KINDS` in `definitions_read_by_site_test`.

**Measured.** On a database of 100 sites, 21 operator gathers on the main site (20 and one over the whole network) and 5 shipped gathers an administrator had changed, on a shared developer machine, a debug build: the migration itself took 8 ms. The first start answered after 10.4 s and the second after 5.2 s, where the release before answered after 6.2 s. The first start wrote 2,526 copies (the 5 changed and the operator's 20 for the main site and the 100 others, and the network's one for the main site) and changed no item: `gather_query` went from 37 rows to the 16 that ship, and `site_gather_query` from 2 to 2,528. The server held 634 MiB with every site's gathers and routers in memory, where the release before held 589 MiB: 45 MiB for 100 sites. Reading every site's gathers at a start or a reload takes the database 0.6 ms. A page asks no statement more than before.


## What S8 built

V11 is closed: every site has its own categories. A site's owner renames, reorders and deletes them, and neither another site nor the main site is touched; what the main site changes reaches no other site.

- **One table, keyed by site.** `category` is keyed `(tenant_id, id)`, and `item` and `category_tag` name both, `(tenant_id, category_id)`, so the database refuses a tag in a category its site does not have. The machine names did not change, and a tag named its site and its category already, so the upgrade writes no tag. A surrogate id for a category was not used: every export, gather, field setting and address says the machine name.
- **What a machine name means.** On a site it is that site's category, and outside a request, on the main site and on a single site install the main site's: `tenant_scope::sql_filter_tenant_strict` for a category, `sql_filter_tag_of_category` for the tags of one. `sql_filter_shared` is gone, and no read falls back to the main site's.
- **The upgrade** (`incompatible_categories_per_site`) runs in one transaction, with planned downtime. Each site gets a copy of every category of the main site that has no owner, and of an owned one it holds a tag in or whose owner is an item of the site. A site that has the name keeps its own. A tag in a category that only another site has, which a `config import` without `--site` could make, gives its site a copy of that category too, with its owner: the owner answers for nothing there, so nobody sees the copy but who administers every category or every one of that kind of owner, and whom the owner's plugin lets in, where one without an owner would be everybody's to read. Stopping there would leave an operator between two releases, after other migrations are done. No two sites had one name before, so there is one category to copy. A copy it makes has no row in `template_origin`: what the site had was the main site's row itself, not a copy of a template.
- **Deleting.** A category's deletion takes that site's tags in it, each as a deletion of one tag, by the service; the foreign key does the same for a statement that skips it. A site's deletion takes its categories. A site with an item was refused before by `item.tenant_id`; with the new cascade that key and the one from the tags to their category would be checked in an order nothing promises, so the trigger `tenant_with_items_stays` refuses it first.
- **New sites and adoption.** `create_site` copies `tags`, `topics` and `stages` (`TemplateKind::Category`), never a tag, and `trovato site adopt-template <site> category <id> [--replace]` any other. A copy has no owner, and an owned category is no template: its owner is an item of the main site. A category's tag type changes only while it has no tag, by `--replace` and by an import (`tag_kind::refuse_type_under_tags`): a tag keeps the type it was made with, and its form, its save and an import judge it by that. A config file names the tag type when it is not `tag`.
- **Stages.** Each site has the category row `stages`, so that the screens and the API that list a site's categories show what they did; renaming or deleting it on a site is refused (`CategoryRefused::Stages`).
- **Races.** Two creations of one name on one site: the key decides, and the second is told the name exists. A tag write locks its category first, and before that waits for the statements deleting sites (the shared side of the advisory lock (96, 1)) in the same statement, since such a statement takes the site's categories: no page or write asks a statement more. A tag made while its category is deleted is refused, or goes with it.
- **Plugins.** The table `category` is closed to every plugin. Were it opened to one (`db_policy::EXCEPTIONS`), it is one site's off a site's host too: `host::sql_scope::scope_categories` limits what a raw statement reads and writes of it to the main site's, and the structured calls do the same. A name that a visible `WITH` query defines is no table, for this and every other rewriting of raw SQL (`host::with_names`). The vocabulary host functions and the owned categories go through the model, by site.
- **Gathers.** A join to `category`, or from it, stays on the site of the row it starts from, so a list of every site's rows on the main site finds each row's own category once.
- **Configuration.** With `--site` a category is the site's own. Without it an export holds the main site's rows of every kind, and the network's: `config_storage::yaml::of_the_main_site` leaves out what another site holds, by the same `holders` that decide for `--site`. It held every site's rows before, without what they refer to, so a fresh install refused the set. It names each other site with the command that exports it. An import without it leaves a tag stored on another site as it is, as it leaves that site's category, with a warning for each site that names no command, since the whole set is not for `--site` (`leave_other_sites_tags`), and refuses a tag under another site's parent before it writes (`refuse_parents_of_other_sites`). A tag whose slug is taken stops an import before it writes anything, where the database refused the row half way.
- **Caches.** The category service keeps each site's rows apart, and a change clears that site's entries alone, on every server.
- **A guard.** `category` is an entry of `KINDS` in `definitions_read_by_site_test`.

**Measured.** On a database with 100 sites beside the main one, 10 categories of the main site and 100,000 tags, the migration took 0.18 s and the whole `trovato migrate` 6 s. It made 1,000 copies, and no row of `item` changed. With 297 of the tags on 94 sites in a category that only another site has, it made 179 copies more and took as long (0.17 s, 0.09 s of it for those copies). The tag list of a category and the lookup of a tag's address read the tags through `idx_item_tag_prefix` and `idx_item_tag_slug` alone (1 ms and less); the stages beside them are one small table with an index for each, which the planner reads whole while it holds a few rows.

## What S9 built

Live is one stage for everyone (`LIVE_STAGE_ID`), changed by the main site alone. Every other stage is one site's, and a site's owner does on their own address all an operator does on the main site: make, name, order, make default, switch, preview, review, publish, discard, undo and delete, on the same screens, API addresses and tools. V12 is closed.

- **Which site a stage is.** `category_tag.tenant_id` of its row in the category `stages`. `stage_config.machine_name` stays unique over the install and `stage_config.is_default` stays the main site's default, because the release before reads both. A stage of another site has a generated `machine_name` there, which nothing shows, and a row in `site_stage` with the name its people gave it (`local_name`, unique on the site, never `live`) and the site's own default mark (at most one a site; none means Live). `models::Stage` is the one reader: `list_all` answers which stages the site in scope has, and `default_of_site`, over the database function `default_stage_of(site)`, where its new content lands. An insert of an item calls the same function.
- **Another site's stage does not exist.** `Stage::find_by_id` finds Live and the site's own. Every review, publish, discard and undo starts from it, so an id of another site is the same "no stage" as one that never was. Publish records name their site (`stage_publish.tenant_id`) and are read by it, also once their stage is gone.
- **The database refuses the rest.** Triggers on `item`, `item_revision`, `url_alias`, `stage_item_revision`, `stage_deletion`, `config_stage_association`, `item_reference`, `item_unique`, `file_managed`, `stage_retired_copy_translation` and `stage_publish` refuse a row whose stage is another site's (constraint `stage_of_its_own_site`); a write on Live runs none of them. (`stage_publish` takes the id of a stage that is gone.) One case is read for the writer instead: a new item of a site in the main site's default stage goes to the site's own default, because the release before gives every site's new content that stage.
- **Access.** An item in a stage of another site is decided as in a stage that does not exist: `StageFacts::OfAnotherSite` in Rust, the same constructor in Lean (`stage_of_another_site_is_missing`), and the stage's site compared with the row's in the file rules' SQL.
- **Permissions.** `use stages` and `publish stages` are no longer network only, and `administer site stages` is new. A new site's `owner` has the three, a migration gives them to every existing owner, and no other role gets one. They are among the permissions a site alone decides about (`SITE_CHOSEN_PERMISSIONS`), so no role of the network gives one on a site.
- **Live on a site.** A site may make it the default of its new content again, and change nothing else of it. The category `stages` itself is changed by no site: its tags are the stages, which have their own screen and permission.
- **No site waits for another.** Publishes take turns on one site only: the lock's key names the site, and the main site's is the one the release before takes. A discard locks nothing for an entry the stage does not hold. What a publish deletes or changes on Live, every site's stage, names the site beside the id, and a deletion waiting for an id that another site has since is dropped unapplied.
- **After a publish.** On the main site every cache is emptied, as before. On a site, that site's item cache generation goes up and the edge drops that site's pages (`purge_of_site`) and what an ordinary save there drops: the pages of the published items, and every page that lists items, since a network wide listing of the main site may hold them. The menu cache knows no site, so it is emptied only when an address, a menu link, a deletion or configuration was published, or an item that a menu link of the site leads to: a menu holds the title of that page and whether it is on Live. A discard does the same, without the edge, which holds nothing of a stage. A stage made, changed or deleted empties the site's own categories.
- **Config.** `config export --site` writes the site's own stages with the names it gave them. `config import --site` brings a stage in as the site's own: the stage that has the file's name on the site, or a new one. Of Live's file a site takes only whether it is the default. A row whose file names a stage the site does not have stops the import before anything is written. Without `--site`, a stage of another site is left out with a warning, and a file of another site's stored row (an export from before has every site's) keeps it in that site's own stage: one that names a network stage goes to the copy the site has of it, and when there is none the import stops before anything is written.
- **A deleted site** takes its stages and what is in them (`tenant_stages_deleted`). What it has on Live still keeps it, as since S8.
- **The migrations.** The first makes the tables and the copies: each site gets a copy of each network stage it had anything in (an item, a version, an address, a menu link, a deletion, configuration, or a publish to undo), with its name, label, visibility and order, of the network's default when that is not Live, as its own default, and of each stage a transition of `workflow.editorial` names, so that no site loses a move it had. The second moves what each site had to its copy, 5,000 items a transaction with all that each holds, and goes on where it stopped when it is interrupted. The third makes one publish record of several sites into one for each, with that site's entries alone, so each site undoes its own part. The fourth puts the refusal above in force.
- **What earlier releases left.** A row that goes from a network stage to its site's copy changed its stage's name and nothing else, so the checks that came after such rows were stored do not ask: the claim on an address (`url_alias_claim`) and the rule on a menu link's parent (`menu_link_stage_rule`) return for it (`stage_became_its_copy`), and a version goes by its item's site, since old ones say the main site's. Two pages at one address and a link under one of another stage stay as they were. Every other write is checked as before.
- **Waiting.** The first and the last file need every table of content. They ask for all at once for less time than the database takes to look for a deadlock, and after that only when every transaction that was in the way has ended, so that no save is stalled again and again. A vacuum is waited for alone and for longer, which makes the database end its own. The log says what the upgrade waits for.
- **Saves of the release before while they run.** It knows the network's stages alone and may save at any moment between the first migration and the fourth. Until the fourth the triggers refuse nothing it saves. What an item holds (translations, addresses, references, unique values, pending changes, versions) names the network's stage as long as the item or its pending change is there, and moves with it in one transaction that holds the item's row, which every save of the item holds too. Whatever else a site writes into a network stage is stored in the site's copy, made then if there is none. Where both the network's stage and the copy have a row of one thing, the newer stays. The moving transaction gives way: it passes over an item somebody holds, and gives up and comes again when it has waited half a second. An undo of a network publish that holds a site's content is refused meanwhile, with nothing written.
- **Pruning.** `trovato stage prune-publishes` deletes old publish records of every site, and with `--site` of that one. The network's stages stay the main site's with what the main site has in them.
- **Commands.** `trovato stage --site <machine name> ...` works on a site's stages.

`workflow.editorial` stays one setting of the main site until S15. Its transitions name stages by machine name. On a site they apply only between Live and the stages the upgrade copied from the network's (`site_stage.copied_from`), where they applied before. A stage a site made itself follows none of them, whatever its name: otherwise a rule of the main site could put on Live what the site's owner has let nobody publish.

## What S11 built

V14 and V15 are closed: every site weights its own search and draws its items through its own lenses. A change on one site, the main site included, reaches no other.

- **Two tables beside the two there were.** `site_search_field_config` holds the search weights a site set, keyed `(tenant_id, item_type, field_name)`, and `site_lens_config` its lenses, keyed `(tenant_id, item_type, lens)`. `search_field_config` and `lens_config` keep their keys, because released plugin migrations write them; what is in them is what the code ships, and every site reads it until it sets its own.
- **What a site owns.** The whole set of weights of one type: its first change copies the shipped set (`search/weights.rs`, `open_in`), so the other fields keep their weights, and from then on only its own set counts. A row with no field name stands for the set, so a set may be empty and two changes at once have one row to take turns at. A lens is owned one by one.
- **The rule is written once for each.** `search_weights_of(site, type)` in SQL answers for the weights, and the search vector (`item_search_vector`), the screens, config export and the static index job all ask it. `display/store.rs` answers for the lenses, from memory: the shipped ones held once and each site's own beside them, so no page asks a statement more. `definitions_read_by_site_test` fails when other code reads the four tables.
- **The live search reads the weights.** An earlier section of this document said only the static index job did. `item_search_vector` builds every item's search data from them.
- **What a change does.** A weight's change queues the site's items of that type for the static index and one job that builds their search vectors again at the next cron run; until S11 the vectors waited for somebody to press "Reindex". When they are built, the site's cached search pages go (`search:<site>`). A lens's change clears the pages drawn through it, by a tag that names the site (`lens:<site>/<type>.<lens>`; the main site's stays `lens:<type>.<lens>`), and reloads that site's lenses alone on every server.
- **Screens.** `/admin/structure/types/{type}/search` and what is under it ask for what the type itself does: `administer site`, and on a site's own host `administer site item types`. Once a site has its own weights the page offers to go back to the shipped ones, after a question (`/search/restore`, the tool `search_weights_restore`). There is no screen for lenses, before or after: a site's come with `trovato config import --site`.
- **Configuration.** `trovato config export --site` and `import --site` carry both. A shipped weight a site took away is a file with `weight: none`, so that it stays away on import. A file that says what the site reads already writes nothing, so importing an export makes nothing the site's own. An import whose lens names a type that neither the set nor the site has, or a field the type lacks, is refused before anything is written, in a dry run too; before, the dry run passed and the import stopped halfway. A lens that is stored as its file says is not judged, for its type may have changed since: such a lens of a type the site does not have is passed over with a warning. A lens may name another of the set, in any order, or one stored. The command loads the stored lenses and the looks of the enabled plugins first, which only a server did.
- **Lists of lenses.** A setting is checked against every name stored, those an operator had used included. The gather editor and the page builder offer the kernel's lenses, the shipped ones and the site's own.
- **Templates.** The weights and lenses the main site has of its own for a template come with it, to a new site and with `trovato site adopt-template <site> item_type <type>`; with `--replace` the site's become the template's.
- **The audit log.** A change of a site's weights or lenses, going back to the shipped weights, and what `adopt-template` brings are in that site's audit log (`search_weights`, `lens`, and the item type's own row), whoever made them and from wherever (S26).
- **They go with the type.** Triggers refuse a weight or a lens for a type the site does not have, and delete both when the site has no type of the name left. Putting a type back as shipped keeps them.
- **The upgrade** (`20270102190531_search_weights_and_lenses_per_site`) only adds, and needs no planned downtime of its own (v0.107.0 cannot run on the database, for other changes of its release; a later build of `main` can). What an operator had set was read by every site, so each site that has the type gets its own copy of it, under the same config id, and finds and draws what it did. The operator's rows stay where they were, marked `superseded`, those of a type no site has too; only an old server reads them, and a later release drops them and the mark. The two lenses that plugins of this repository ship are recognised by what they say, also when an old `config import` had filled the defaults in, and copied to nobody. For a plugin outside it nothing says what it shipped: a lens of a type it brings, and any other lens or weight that may be its own, is copied, and stays shipped too.
- **An old server beside this one, or after a rollback.** It shows and writes the two shared tables, and the search vectors come from `item_search_vector` in the database, which reads each site's copy. So a weight changed on its search page does nothing to search for a type that had weights at the upgrade, and a lens it imports is drawn by old servers alone. What it writes counts as shipped, so after upgrading again it stays hidden behind the copies and only a site without one reads it: the change has to be made again on the new release. Telling such a write from a plugin's or the kernel's migration would need a mark on every migration's run, and a mark forgotten once would put a shipped setting over an operator's.

**Left for later.** One static index per site is S12. Dropping the superseded rows and the columns `superseded` and `shipped` waits for a release after this one.

## Design decisions

### Resolution

A new `TenantResolution::Host` variant, alongside the existing `Default` and
`Header`. `TenantResolution::from_lookup` (`middleware/tenant.rs:42`) grows a
`"host"` arm. Host mode:

- Normalises the request's `Host` header only (never `X-Forwarded-Host` — a
  reverse proxy is expected to strip/rewrite that header before it reaches
  Trovato, since the kernel does not use it for anything): lowercase, strip a
  trailing `:port`, strip a single trailing `.` (a syntactically valid FQDN
  form), and run the result through IDNA/Punycode normalisation (via the
  `idna` crate, the one new dependency this design needs: the standard set
  has no IDNA/Punycode implementation, and the kernel's own `tenant_domain`
  check must agree with what a browser's URL bar normalizes a host to, or a
  host that resolves in the browser 404s in the kernel) so `café.example.com`
  and `xn--caf-dma.example.com` resolve to the same row.
- Looks the normalised host up in an in-memory `HashMap<String, TenantContext>`
  built at startup from the `tenant_domain` table (below) and refreshed
  through a new `CacheKind::TenantDomains` generation bump whenever a domain
  or site changes — never a database query per request. The map is held in
  an `ArcSwap<HashMap<String, TenantContext>>` on `AppState`'s runtime
  config, so a refresh swaps a new map in without a lock on the read path.
- Unknown host → `404` with no tenant inserted into request extensions at
  all (not the default tenant, not an empty one) — handlers that need a
  tenant must fail closed, not fall back silently. This is enforced by a
  fallback route registered after the tenant-resolution middleware returns
  a marker that short-circuits the router (an `Err` response built directly
  in the middleware, same pattern as `check_installation`'s early return).
- Exempt from host resolution, checked by exact path prefix before the host
  lookup runs at all: the main site's configured host (see "The main site's
  host" below), `/health`, and the certificate-authorization endpoint (see
  "TLS" below). These see `TenantContext::default_tenant()` (the main site) or
  no tenant context (the cert endpoint, which answers from the map directly
  and never reaches a handler that needs one).
- `Header` mode keeps its current doc comment plus an explicit line: proxy-only,
  never reachable from a public listener, and superseded by `Host` mode for
  real deployments — kept only for the test harness that already depends on
  trusting a header deliberately.
- `Default` mode is unchanged: one static `TenantContext::default_tenant()`
  construction, no map lookup, no behaviour change for single-site installs.
  This is the only mode in play unless an operator sets
  `TENANT_RESOLUTION_METHOD=host`, so existing installs see zero difference
  — satisfies the "single site installs stay unchanged" constraint directly.

`subdomain` and `path_prefix`, named in the old doc comment, are retired from
the comment (superseded by `host`, which subsumes "subdomain of a base
domain" as one row in `tenant_domain` and needs no separate code path).

### `tenant_domain` table and domain management

```sql
CREATE TABLE tenant_domain (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    hostname VARCHAR(255) NOT NULL UNIQUE,
    is_primary BOOLEAN NOT NULL DEFAULT FALSE,
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::BIGINT
);
CREATE INDEX idx_tenant_domain_tenant_id ON tenant_domain(tenant_id);
CREATE UNIQUE INDEX uq_tenant_domain_primary ON tenant_domain(tenant_id) WHERE is_primary;
```

`hostname` is stored already normalised (lowercase, no port, no trailing dot,
IDNA-folded) so the in-memory map is a direct `HashMap` lookup with no
per-request normalisation beyond the request's own `Host` header.

Creating a site under the base domain (`BASE_DOMAIN` setting, e.g.
`trovato.site`) inserts one `tenant_domain` row at creation time —
`{machine_name}.{BASE_DOMAIN}` — with `is_primary = true`; no separate
provisioning step, no DNS work (wildcard DNS already points `*.trovato.site`
at the install). A custom domain is a second `tenant_domain` row, added only
by a network administrator (CLI or admin screen — see "Creating a site"),
never by a site owner — this keeps self-service domain proof (DNS TXT
verification) out of scope as the prompt directs, as a clearly named backlog
item rather than a half-built feature.

A custom domain is refused at insert time, in the service function both the
CLI and the admin screen call through, if it equals the base domain, is a
subdomain of it, or matches a reserved-host list (`www`, `admin`, the
main site's configured host, `localhost`, any RFC 6761 special-use name). This
check lives in one function so there is one place to extend the reserved list.
**Amended in BG44:** the main site alone may take the `BASE_DOMAIN` apex
itself, through `trovato site domain add default {BASE_DOMAIN}`
(`tenant_service::add_domain`), so the main site's front page answers
there as well as on `NETWORK_HOST`; the domain stays out of the main
site's address, which remains `SITE_URL`.

### The main site's host

A `NETWORK_HOST` setting (env var, read at startup like `SITE_URL`) names the
one host that serves signup, network administration, and incoming webhooks —
exempted from tenant resolution entirely and always carrying
`TenantContext::default_tenant()`. Single-site installs that never set
`TENANT_RESOLUTION_METHOD=host` never set this either; it only matters once
host mode is on. `/health` and the certificate-authorization endpoint are
exempted the same way, by exact path match, ahead of the host lookup.

### TLS

Kept outside the kernel, per the KISS constraint — no certificate code ships
in `crates/kernel`. Two cases, both documented in the operator guide
(`docs/deployment/`, new section):

1. **Subdomains of the base domain**: one wildcard certificate obtained via
   DNS-01 (e.g. certbot with a DNS plugin, renewed by cron outside Trovato).
   Every subdomain is covered without any on-demand issuance, so a flood of
   signups cannot touch a certificate authority's rate limits.
2. **Custom domains**: the guide describes a reverse proxy in front of
   Trovato (Caddy's `on_demand_tls`, or equivalent) that asks an
   authorization endpoint before issuing a certificate for a name it has not
   seen. That endpoint, `GET /_tenant/domain-allowed?domain=`, is served by
   the kernel but reachable only from loopback or with a shared secret
   (`DOMAIN_CHECK_SECRET`, compared with constant-time equality) — never from
   a public listener. It answers purely from the in-memory map (no query):
   `200` only for a hostname with an existing `tenant_domain` row that is a
   custom domain (not itself a subdomain of the base domain, which the proxy
   already covers with the wildcard cert), `404` otherwise. This is exactly
   the guard the prompt asks for: a stranger signing up for
   `yourname.trovato.site` can never cause on-demand issuance, because that
   name already carries the wildcard cert and the endpoint only answers yes
   for administrator-added rows.

The guide states plainly: set `TRUSTED_PROXIES` to the proxy's address, or
every per-IP rate limit bucket collapses onto the proxy's one IP.

### Cache invalidation per site

**Amended by BG57.** Unchanged in what it caches; two lines below no
longer hold under the self contained rule: sessions are per tenant with
accounts since BG56, and the whole kind generation bump is reopened as
per site invalidation (S24, BG62, on Jeremy's ruling of 2026-12-12 that one
site's writes never clear another site's cache).

Every cache key that is per-site data gains a tenant component so a write on
site A's generation bump, or Redis key, never touches site B's entries:

- In-process moka caches (`permissions.rs` `user_cache`, the item, field
  access, gather, category and navigation caches): key type becomes
  `(Uuid, Uuid)` (tenant_id, existing key) rather than growing a second cache
  per tenant — one cache, tenant-qualified keys, so memory scales with active
  working set rather than with site count times cache capacity.
- `RedirectCache` (`services/redirect.rs`): key becomes
  `(Uuid, String, String)` (tenant_id, path, language); the existing
  10,000-entry cap is one cap for all sites, of which each site holds at most
  a fifth (BG66a, see "Noisy neighbours"), so one site's distinct paths never
  keep another's out.
- A write on one site invalidates that site's entries only: `bump_tenant`
  (`cache/generation.rs`) sends the site and the kind as an entry in a Redis
  stream, and every server drops that site's entries of the kind and no
  other's. A write that is not one site's, an operator action on the network
  host, a catalogue or template change, a Redis reset, still clears the whole
  kind. The mechanism, the kinds converted and the numbers are in
  [Invalidation per site](cache-invalidation.md#invalidation-per-site).
  History: until 2026-12-12 this section kept the whole-kind bump, on the
  argument that a generation per site would cost a locked map read on every
  cache read; the measurement (a hit rate of about 1% with one write in ten
  reads across 1,000 sites) showed that choice cost more, and the stream needs
  no read on the hot path.
- Redis-backed state (sessions, rate limit buckets): sessions are
  user-scoped, not site-scoped, by the "WebAuthn and login" decision below,
  so they need no tenant key. Rate limit buckets stay per-IP/per-user, and
  each site's own host also counts in a request and a write budget of the
  site's (BG66a, see "Noisy neighbours").

### Per-site settings

**Amended by BG57.** A site's settings are its own rows, and none falls
back to the network's: the fallback in `SiteConfig::get_for_tenant` and
the network only registration and comment settings are violation V19, closed
by part S15 (BG52a already gave a site its name, slogan, front page and
plugin variables). The main site's own rows stay the operator's,
including the infrastructure keys stored in the database. The `env:` rule
below is unchanged.

`site_config` gains a composite primary key `(tenant_id, key)` via a
migration that:
1. Adds nothing new to the column set (the `tenant_id` column already
   exists, defaulted to `DEFAULT_TENANT_ID`, from `20260330000007`).
2. Drops the old `key`-only primary key and its implicit unique index.
3. Adds `PRIMARY KEY (tenant_id, key)`.
4. Changes `SiteConfig::set` and `config_storage/direct.rs::save_variable` to
   `ON CONFLICT (tenant_id, key)`, both taking an explicit tenant id rather
   than defaulting — the two existing default-tenant callers (`SiteConfig::set`
   itself is kept as a thin wrapper over a new `set_for_tenant`, same pattern
   as `get`/`get_for_tenant`) pass `DEFAULT_TENANT_ID` explicitly so no
   call site is silently correct by accident.

Every existing row keeps its current `(DEFAULT_TENANT_ID, key)` identity —
the migration changes the key, not the data, so a single-site install's
settings are bit-for-bit unchanged after migrating.

`env:`/`literal:` resolution (`get_resolved`, `site_config.rs:207`) applies
only when reading for the default tenant — `get_resolved_for_tenant` for a
non-default tenant returns the stored string unresolved, even if it happens
to start with `env:`, so a site owner's literal text is never treated as a
secret reference and a site role can never read an environment variable by
typing the right prefix into a per-site field. (This matches "a per site
`env:` value is returned literally" in Verification.)

Site roles may write only an explicit allowlist of per-site keys — site
name, slogan, front-page gather choice, theme choice among installed
themes, per-site `SITE_URL` override (see below), comment defaults. A
network-only key (`user_registration`, upload MIME allowlist, comment trust
threshold defaults, rate-limit overrides, anything security-relevant) is
always read through `SiteConfig::get`/`get_resolved` (default tenant, both
unchanged signatures) regardless of what a site's own row might hold — the
read path for those specific keys never calls `get_for_tenant` at all, so a
site row for a network-only key cannot override anything even if one exists
(and the write-side allowlist means one normally cannot exist, but the read
side does not trust that invariant alone).

Per-site `SITE_URL`: derived at request time from the resolved tenant's
primary `tenant_domain` row (`https://{hostname}`), not stored as a
`site_config` value — this avoids a second source of truth that could drift
from `tenant_domain`. Feeds, sitemap, and canonical-link helpers that
currently read `state.runtime().site_url` take a tenant-scoped accessor that
falls back to the process-wide `SITE_URL` (the main site's own address)
only when no domain row exists yet (practically: during the tenant's own
admin session before its first domain is attached, which cannot happen under
this design since domain creation is part of site creation).

**Amended in part 5 (BG4g).** Built as `AppState::base_url`: the scheme,
and a port when `SITE_URL` names one, come from `SITE_URL`, not a fixed
`https`, so a development network on `http://localhost:3000` links its
sites as `http://{hostname}:3000`. A site with no primary row uses its
first domain (oldest, then by name) rather than `SITE_URL`; `SITE_URL` is
left only for a tenant with no domain at all. The map is the resolution
directory's, filled by the same statement.

### WebAuthn and login across sites

An account belongs to one site (BG56), and so do its sessions and its
passkeys: a session is signed out on any other host, and a passkey is looked
up among the site's own accounts. (This section was written when accounts
were network wide; the relying party below is unchanged and is BG40's.) The existing
WebAuthn relying party is built once from the process-wide `SITE_URL`
(`state.rs:1121-1128`) and stays that way: the RP ID is the network's
registrable domain (e.g. `trovato.site`), not a per-site subdomain, because a
WebAuthn credential's RP ID must be a registrable domain suffix of every
origin it is used from — binding credentials to the network's base domain,
rather than to whichever site a user first registered on, is what lets the
same passkey work when that user later visits a different site on a
different subdomain of the same base domain. A custom domain cannot
participate in the same RP ID (a different eTLD), so a user signing in on a
site's custom domain authenticates against the main site (redirect
through the existing session flow) rather than registering a second,
domain-bound credential — documented as a known limitation, not fixed here,
since WebAuthn's origin binding makes "one passkey, any domain" impossible
without a cross-origin ceremony this run does not build.

**Amended in part 5 (BG4g): the code binds passkeys to `SITE_URL`'s own
host, not to the base domain.** `services/webauthn.rs` `build_webauthn`
takes the RP ID from `SITE_URL`'s host (`trovato.site` when the network is at the apex, not
a site host) and the origin from `SITE_URL` exactly, without
`allow_subdomains`. So a passkey ceremony on any site host, under the base
domain or not, fails the origin check, and passkeys work on the network
host only. The relying party stays the network's, as decided; widening it
(an RP ID of the base domain with subdomains allowed) changes which
credentials an existing install accepts and is left for the roles and login
part. The operator guide says so.

### Plugins


**Amended by BG57.** A plugin variable a site has not set reads the
plugin's own default, not the network's row (S15). Queued jobs keep their
site; timers and `tap_cron` become per site (S22, BG66b).
No change to any existing SDK function signature (the frozen-API constraint).
Tenant reaches plugin code through additive fields only:
- `host/cache.rs` key format grows an optional tenant segment:
  `plugin:{tenant_id}:{plugin_name}:{bin}:{key}` when the request's tenant is
  non-default, kept as today's `plugin:{plugin_name}:{bin}:{key}` for the
  default tenant — so a single-site install's cache keys are byte-identical
  to today's, and multi-tenant installs get isolation automatically from the
  request's own `TenantContext`, with no SDK change the plugin author has to
  opt into.
- `host/variables.rs` (`site_config`-backed, `plugin.{name}.{key}` keys):
  same treatment — reads and writes go through the already-tenant-aware
  `SiteConfig::get_for_tenant`/`set_for_tenant` using the request's resolved
  tenant, with no new WIT function.
- Queue/cron jobs (`cron::ClaimedJob`, `services/embed_index::EmbedJobPayload`):
  gain an additive `tenant_id: Option<Uuid>` field, `None` meaning
  network-wide (today's only case). A job enqueued from a tenant-scoped
  request path carries that tenant; a job's handler that touches per-site
  data reads it back and scopes its work, the same pattern `FileService`
  already has with `upload`/`upload_for_tenant`.
- `db_policy.rs`'s `PROTECTED_TABLES` blocklist is unaffected; it already
  keeps plugins off `user_tenant`. Per-scoped-column, host mode does **not**
  drop the kernel tables' `tenant_id` default (`DEFAULT_TENANT_ID` stays the
  fallback for every scoped column) — a write that forgets to set it lands on
  the default tenant rather than failing. This is a deliberate choice,
  not an oversight: dropping the default would mean every one of the ~15
  existing insert call sites across kernel and plugins needs an audited,
  simultaneous change to pass `tenant_id` explicitly, in the same migration
  that flips the default, or every un-migrated call site starts failing
  inserts outright on a NOT NULL violation with no default. That is a bigger,
  riskier single commit than this design accepts for the first part.
  Landing the scoping (every read/write call site threading the request's
  tenant through) first, verified by the isolation test suite, and dropping
  the default in a follow-up part once every call site is audited and
  passing, is the safer order — named here as explicit follow-up work, not
  silently deferred.

### Plugins per site

Plugin code is shared as a catalogue, and enablement is per site. The
operator installs, upgrades and removes plugin code and enables or disables a
plugin network wide (`plugin_status`, unchanged); in `host` mode each site
then runs a catalogue plugin by the plugin's policy (`plugin_site_policy`, no
row meaning `required`) and, for `site_choice` and `operator_assigned`, the
site's own row in `plugin_tenant`:

- `required`: every site runs it; none can switch it off. The default, so
  every existing plugin keeps running on every site after the upgrade.
- `site_choice`: a site runs it once the site enables it; the seeded owner
  role holds `administer site plugins` for that.
- `network_only`: no site's own host runs it, and no site is offered it.
- `operator_assigned`: only the sites the operator enabled it for run it
  (`trovato site plugin enable`), and no site's own roles list, enable or
  disable it, even where it runs. For one site's own plugin. Each per site
  row records whether the operator or the site stored it, and only the
  operator's rows count here: a row a site's owner stored while the plugin
  was `site_choice` does not keep it running once the operator makes it
  `operator_assigned`.

A switch is decided and stored under a share lock on the plugin's policy
row, and a policy change takes that row's update lock, so a site's switch
decided on a policy the operator is replacing either finishes before the
change or waits for it and then decides on the new policy.

Where it is switched. The operator's screens are `/admin/network/sites` and
`/admin/network/plugins`, in the admin's Network group, on the main site
only (`administer site`). A site's own roles use `/admin/config/plugins`, in
Configuration on the site's own host only (`administer site plugins`). Each
page exists on one kind of host: a registry entry says where (`At`), read
from the request's tenant scope, so the sidebar, the dashboard, the landing
pages, admin search and "Who can do this?" list a page exactly where its route
answers, and the other hosts answer the not found page. The site's page lists
the `site_choice` plugins with a switch and the `required` ones as on and
locked, and never names a `network_only` or `operator_assigned` plugin: a post
naming one is refused with the words an unknown plugin gets. Every switch is
`set_by_member`, so a policy the operator changed after the page was drawn
refuses that plugin under the lock above. Turning a plugin off asks first and
says that the site's pages and tiles stop while its data stays.

Two new tables rather than a wider `plugin_status`: the per site rows and the
policy touch none of `plugin_status`'s readers (the plugin admin, the CLI, the
config export and import, the migration runner, startup), whose statements
pinning its columns stay byte identical. Only `host` mode reads them.

The decision is one in memory function, `plugin::site_plugins::active_here`,
answered from a snapshot loaded at startup in `host` mode and rebuilt on a
`CacheKind::SitePlugins` bump (and every minute, bounding a missed bump), so
no request runs a query for it. Reloads run one at a time, so the last to
finish holds what was stored last. Outside a `host` mode request (a single
site, `header` mode, the CLI, a network wide job) it answers yes for
everything enabled network wide, so nothing there changes. On a site's host, and in a
job enqueued from it, these ask it: the tap registry hands out no handler of
a plugin the site does not run (taps, form alteration, cron and queue work
for the site, field access and item access), the plugin gates and plugin
served routes answer the not found page a path nothing serves answers, and
the plugin's menu entries, local tasks, seeded gathers, gather filters,
relationships and sorts, field kinds, static files, `plugin-api`
invocations and audit rows are absent, as are the OAuth, image style and
locale services of those plugins. Cached field access answers carry the
snapshot's epoch, so none made before a switch is read after it, and a
change queues a purge of every page the edge cache holds, since a cached
page may carry what the plugin rendered and pages carry no site tag.

**Amended in BG52b: the main site.** Part 10 answered yes for every
plugin on the main site too, so a plugin the operator assigned to one site
(one site's own plugin) also ran, and served its routes, on the main
site. The main site now decides like a hosted site, for the default
tenant: a `site_choice` or `operator_assigned` plugin runs
there only when it is enabled for that site (`trovato site plugin enable
default <plugin>`), while a `required` plugin runs there as everywhere and a
`network_only` plugin runs there because that is where it belongs. The same
`active_here` and `here` answer it, from the same snapshot, so the network
host still runs no query for it.

**Amended by BG57:** the items in the next paragraph are violations V27 and
V28, closed by parts S22 (BG66b) and S25.

Not yet asked, and listed under "Left for later" in part 10: plugin timers,
which are network wide (one per owner and name, with no site, as part 4
left them); a plugin's network wide `tap_cron`; and the registries built
once at startup from the network's plugins (assistant scopes, page builder
components, declared permissions, plugin template directories), though
every tap behind them is filtered. Item types and fields a plugin
registered are stored definitions and stay, as they do when a plugin is
disabled network wide.

A plugin's migrations run once per install: the code is shared, its data is
per site. A disabled plugin's stored data on a site stays where it is. Plugin
cache keys, variables and jobs are already per site (part 4). A plugin owned
table holding one site's content names its site in `tenant_id`, stored by a
trigger from the item the row is about (`book_page`, `editing_lock`,
`doc_ingest_status`, and `item_translation` until it became a view; `redirect` since part 3). The owning
plugin reads and writes those rows by item id, so its SQL over them is
scoped to the site on a site host (`tenant_scope::PLUGIN_SITE_TABLES`), and the trigger
stores each row on its item's site. Structured calls over them are filtered
by site since BG54a, and raw SQL since BG54b; see "Plugin storage per site" below.

Site uploaded plugin code (tier 2) is after 1.0. Catalogue code is vetted by
the operator, which is why `raw_sql` and the per plugin table allowlist in
`plugin/db_policy.rs` are acceptable for it. Code a site uploads would need
more: no raw SQL at all; database access the host scopes to the site (every
structured read filtered by the site, every write storing it, unique keys
that include it); fuel metering, on by default since B365, so one site's plugin cannot spend
another's CPU; and its migrations namespaced per site or refused, since a
shared table created by one site's code is a channel to every other site.

### Plugin storage per site

BG54a. Hosted tenancy part 2 refused, on a site's own host, every plugin
statement that named a per site table, because plugin SQL names no site
and would read or change every site's rows. Catalogue plugins are vetted by
the operator, which is why `raw_sql` and the per plugin table allowlist are
acceptable for them; what they lacked on a site host was scoping. The host
now scopes the structured calls itself, so a plugin written with no notion
of sites reads and writes only the request's site there.

**What is scoped.** On a site's own host (`tenant_scope::on_site_host()`,
which a job enqueued from a site runs on too), a structured call (`select`,
`insert`, `insert-many`, `update`, `delete`, `upsert`, and every op of
`batch`, which runs through the same statement builders) on any of these
tables is filtered and stamped by the request's site instead of refused:
`tenant_scope::PER_SITE_TABLES`, `tenant_scope::SITE_TAGGED_TABLES`,
`tenant_scope::PLUGIN_SITE_TABLES`, and every table a loaded plugin declares
per site (below). Off a site host (the main site, `header` mode, a single
site, the CLI, a network wide job) nothing changes. The allowlist
(`db_tables`, `DbPolicy::check_table`) and the protected tables with their
owner exemptions keep every refusal they had. The kernel's own claims and
references (`item_unique`, `item_reference`), written only by the kernel's
item writes, stay refused on a site host, as does a scoped table that has no
`tenant_id` column (`group_membership_role`): fail closed.

**Filtered and stamped.** Whether a table's `tenant_id` may be `NULL` is read
from the catalog, once per table per process (`host::table_shape`):

- A read adds `tenant_id = '<site>'` to the statement's conditions. Where
  `NULL` means network wide (`group_type`, `plugin_queue`
  and the other `SITE_TAGGED_TABLES` whose column is nullable), it adds
  `(tenant_id = '<site>' OR tenant_id IS NULL)`: the network's rows are
  every site's to read. Only the kernel's tables say so: a declared plugin
  table whose `tenant_id` may be `NULL` keeps its `NULL` rows from every
  site.
- An insert (and every row of `insert-many`) stores `tenant_id = '<site>'`,
  whatever the plugin sent; a different value is overridden and logged.
- An update or delete adds `tenant_id = '<site>'` to its conditions, with no
  `OR tenant_id IS NULL`, so a network row is never written from a site's
  host: the write changes nothing, and a guarded `batch` op is refused with
  `ERR_DB_GUARD_UNMATCHED`. An update (or an upsert's update list) that names
  `tenant_id` is refused with `ERR_PARAM_DESERIALIZE`.
- An upsert stores the site as an insert does; its conflict target gains
  `tenant_id` when the table's unique key is the target plus `tenant_id`;
  and its `DO UPDATE` carries `WHERE <table>.tenant_id = '<site>'`, so a
  conflict with another site's or the network's row updates nothing.

The site is inlined as `tenant_scope::sql_filter` inlines it, a printed
`Uuid`, never taken from plugin input. A text value bound for a column that
is not text (a `uuid`, a number, `jsonb`) is cast to the column's type,
`$n::uuid`, read from the same catalog shape: before, such a statement
failed (`uuid = text`), which is why `trovato_spam`'s verdict write by
comment id never landed anywhere; a statement that ran before runs with the
same text.

**Plugin tables declared per site.** A new optional manifest key,
`[capabilities] site_tables`, lists the plugin's own tables whose rows each
belong to one site. Adding a key is allowed by the frozen contract; no
existing key changes. Each listed table must also be in `db_tables`, be a
valid identifier in lowercase (the kernel's DDL names it unquoted, where
PostgreSQL folds `Item` to the kernel's `item`) and not be a kernel table (a per site, site tagged,
network only or protected table), checked when the manifest loads, and must
be created by the plugin's own migrations, checked when they run. After the
plugin's migrations, on every start, the kernel makes each declared table
per site (`plugin::site_tables::make_per_site`), in the migration runner's
transaction and logged per table, reading the catalog first so a table
already per site takes no lock:

- `tenant_id UUID NOT NULL DEFAULT '<network tenant>'` (the kernel's
  `DEFAULT_TENANT_ID`) when the table has none, so every existing row, and
  every row of a single site, is the network's, as before;
- every unique constraint and unique index that does not have `tenant_id`
  among its key columns (an `INCLUDE` column makes nothing unique), rebuilt from its own definition with `tenant_id` first, so two
  sites may each hold a row of one key. A primary key is the row's identity
  and stays as it is (a plugin keys rows by a generated id or by an item's,
  which no two sites share), as does a unique key a foreign key depends on;
- an index that leads with `tenant_id`, unless a widened key already does.

Off a site host a structured upsert whose target was a widened key finds it
the same way (`ON CONFLICT (tenant_id, slug)`, the row's `tenant_id` the
network's), so a single site's upsert keeps working after the key widens.
A plugin's own raw SQL naming a widened key in `ON CONFLICT` must name
`tenant_id` too: declaring a table with a non primary unique key is a change
its raw SQL has to follow, and the plugin's previous release, which names
the old key, cannot run against the widened table: such a declaration ships
in a release that is not served beside the one before it. No in tree plugin
declares such a table.

**Gathers and `query.run`.** On a site's own host a gather, and a plugin's
`query.run`, over a declared table, as the base or a join, lists the
request's site's rows only, as over the kernel's per site tables
(`tenant_scope::gathers_per_site`). Off a site's host they read it as
before.

**The three plugin site content tables** (`book_page`, `editing_lock`,
`doc_ingest_status`; `item_translation` was a fourth until translations became
items) stay trigger stamped: their triggers
store the item's site whatever writes the row. Their plugins declare them in
`site_tables` too, so one rule covers every table; the helper finds the
column there and adds the index. Structured calls over them are now filtered
by site. A structured write to one of them on a site host that names an
item the site does not hold (or none) is refused with
`ERR_ITEM_ACCESS_DENIED`: the trigger would store that item's site, putting
the row on another site. Raw SQL over them stayed open on a site host in BG54a, as
part 10 left it, because their plugins write them by raw SQL (the book's
outline, the document ingest's status on every item save); BG54b scopes it,
below.

**Raw SQL (BG54b).** On a site's own host `query-raw` and `execute-raw` are
parsed with the guard's parser (`host/sql_guard.rs`) and rewritten by
`host/sql_scope.rs`; the printed statement is what runs. Off a site host the
statement runs unchanged, byte for byte. The scoped tables are the same set
BG54a scopes for structured calls: `PER_SITE_TABLES`, `SITE_TAGGED_TABLES`,
`PLUGIN_SITE_TABLES` and every table a loaded plugin declares in `site_tables`.
Every instance of one gains its site predicate, by its alias (or its name):

- in the `WHERE` of the `SELECT`, `UPDATE` or `DELETE` that names it in `FROM`,
  `USING` or an inner join;
- in the `ON` of an outer join that names it on the nullable side, so a
  `LEFT JOIN` keeps its outer rows (a `RIGHT JOIN` puts what is on its left in
  its `ON`);
- in every subquery, CTE, `UNION` branch and `EXISTS`, each on its own.

A `SITE_TAGGED_TABLES` read takes `(t.tenant_id = <site> OR t.tenant_id IS
NULL)`, the network's rows being every site's; its writes, and every other
scoped table, `t.tenant_id = <site>`. The site is a printed `Uuid` literal,
never plugin input.

Writes. An `INSERT` into a scoped table gains a `tenant_id` column set to the
site, replacing a value the plugin supplied (logged as a warning); `INSERT ...
SELECT` has its `SELECT` scoped too, and needs a column list. `ON CONFLICT` must
name a target, and the target gains `tenant_id` (a widened key of a declared
table); the four trigger stamped tables are keyed by their item, so their target
is left as written. An `UPDATE` that sets `tenant_id` is refused. A trigger
stores the site of the item a row of those four names, whatever the statement
says, so before the statement commits the host checks that no row it wrote is
another site's, and rolls back and refuses with `item-access-denied` if one is
(a book page or a conversion status for another site's item).

**Refused shapes.** The rewriter fails closed: a shape it cannot scope is refused
with `table-not-declared` and logged with the statement and the reason, never
run unscoped. The guard rejects `TABLE x` first, with `ddl-rejected`. The rewriter refuses `ts_stat` (SQL text in a string), `item_search_vector` (reads items inside the database), `group_stats`, `group_membership_role`, `item_aggregate` (no site column), `tool_invocation`, `erased_account` and `audit_network_actor` (the network only), and any write to `audit_log`, which a site may only read;
a column alias list or an aliased join over a scoped table; a scoped
table used as a function; a `FULL JOIN`, or an outer join with `USING` or
`NATURAL`, over a scoped table; an `INSERT` with no column list, `DEFAULT
VALUES`, `SET`, or a source that is not `VALUES` or a plain `SELECT`; `ON
CONFLICT` with no target or `ON CONSTRAINT`; a write to `item_unique` or
`item_reference` (only the kernel writes them); and any statement in which the
number of scoped table instances found does not equal the number scoped. A
table named only through a view is not seen: no kernel view covers a scoped
table. A plugin whose raw read is refused may fall back to a structured call, as
`trovato_book` does for its outline reads, which join `item`.

**Operator backfill.** A hosted operator whose plugin ran on one site before
it declared its tables moves the network's rows onto that site:
`trovato plugin site-tables <plugin> --assign <site>` sets `tenant_id` to
the site on every row of the plugin's declared tables that holds the
network tenant, in one transaction, and prints the count per table;
`--dry-run` makes the same moves, counts them and rolls back. It refuses
unless the plugin is `operator_assigned` and the operator's own rows enable
it on exactly that site (a member's row runs nothing under that policy),
because only then are all its rows that site's; it holds the policy row
exclusively until it commits, so no switch lands meanwhile. A trigger
stamped table keeps what its trigger stores, and a row the trigger keeps on
the network is not counted as moved.

**Left for later** (since BG57: S21 declares the remaining
plugin tables that hold site data, S22 and S25 take timers, `tap_cron` and
the registries). Plugin
timers, a plugin's network wide `tap_cron`, the startup registries, and the
config export of plugin policy (follow ups named in part 10). Uploaded
plugin code per site, fuel metering and namespaced migrations (tier 2,
after 1.0). `item_embed_status` (`trovato_semantic`), keyed by item but
with no `tenant_id`, is not declared: its site scoped jobs would stop seeing
the network's existing rows until a backfill by item, which the operator
command does not do.

### Uniqueness per site

**Amended by BG57.** Gathers are no longer shared ("What S7 built"). A site's
gathers are its own rows keyed `(tenant_id, query_id)`, a catalogue gather (shipped by the
kernel or a plugin) is read by its identity and hash and may be shadowed by
the site's own copy, and a gather an operator writes on the network serves
the main site only or is copied into sites as a template (S7; see
"Catalogue definitions, templates and a site's own"). Tile machine names
become unique per site too. The amendments below are the history of parts 2,
5 and 9.

- `url_alias`: unique constraint becomes `(tenant_id, alias, language, stage_id)`.
- `redirect`: gains `tenant_id` (its own migration, once it exists — see
  recheck above) and its lookup key becomes tenant-qualified the same way.
- Gather queries: **shared**, not per-site, chosen because it is the smaller
  change — a site-specific listing is expressed as a shared query's existing
  tenant-scoped *filter* (every gather already takes a `WHERE` set; adding
  "scope to the request's tenant" is one more implicit filter clause applied
  by `GatherService`, rather than a second copy of every query definition per
  site). This reuses `GatherQueryBuilder::with_tenant` (previously dead code)
  as exactly this implicit filter's implementation.

  **Amended in part 2 (BG4d): the filter is the default, not an opt in.** In
  `host` mode every gather over a per site table (one that carries
  `tenant_id`: `item`, `item_revision`, `comment`, `category`,
  `category_tag`, `category_tag_hierarchy`, `url_alias`, `menu_link`, `tile`,
  `file_managed`, listed once in `tenant_scope::PER_SITE_TABLES`) is filtered
  to the request's site. A definition opts out only with an explicit
  `"network_wide": true`, and such a gather is served on the main
  site only: on a site's own host `GatherService::get_query` and
  every path lookup answer as if it did not exist, and if one is executed
  there anyway it is filtered like any other. The earlier wording
  (`scope: "tenant"` opts a query in) defaulted open: a definition someone
  forgot to flag listed every site's content on every site, the exact leak
  this design exists to prevent, and nothing would ever notice the missing
  flag. Defaulting closed turns the same mistake into a listing that shows
  only the site's own rows, which is visible and harmless, and makes the
  one deliberate cross site listing (the main site's front page) say so in its
  definition. In `default` mode nothing changes: no scope exists, so no
  filter is added and `network_wide` is ignored.

  What a viewer may see of a field is decided by the main site's types there,
  which say nothing of a comment type another site changed or made. So in a
  `network_wide` gather no field that a comment type adds, on any site, is shown,
  filtered, ordered or joined by for anyone but an administrator of the network.
  The subject and the body are. A filter offers only the main site's own values.

  **Amended in part 5 (BG4g): a site may own a gather.** "A gather route
  and a feed added on a site serve there and never on another" needs a
  definition that belongs to one site, so `gather_query` gains a nullable
  `tenant_id` (migration `20261227000100`, expand only: `NULL` is shared,
  and every existing row and every row an older binary writes stays
  shared). A gather first saved on a site's own host stores the site; one
  saved anywhere else is shared. Query ids stay globally unique. A site's
  own gather is invisible on every other host (`GatherService::get_query`,
  `list_queries`, path lookups and tag routes), its routes and feed are in
  that site's router only, and a save or delete from a host that does not
  see it changes nothing. The owner is kept beside the definition in
  `GatherService`, not in `GatherQuery`, so config files, the API and every
  plugin see the definition unchanged.
- Refusing a source path that collides with a kernel or plugin route: a new
  `is_reserved_path(path: &str) -> bool` function (one place, used by both
  `Redirect::create` and the alias-creation path) strips a leading language
  prefix (reusing the same prefix-stripping the language middleware already
  does) and then checks the stripped path against: a literal-prefix list
  (`/user`, `/admin`, `/api`, `/files`, `/health`) and the full set of
  registered route paths (kernel routers already built at startup, read
  once at check time, not per request — this check runs only on a write, not
  on every read). `check_redirect` (`middleware/redirect.rs:30-38`) gains
  `/user` to its skip list, closing the exact phishing hole the prompt
  names: a site owner's redirect can no longer shadow `/user/login`.

### Roles

**Amended by BG57.** Accounts are BG56's, as landed (the bullet "An account
belongs to one tenant" below). One thing below still changes: on a site's
host a user's effective roles are the site's own only, their assignments on
the site plus the site's `authenticated user` (or, signed out, its
`anonymous user`). Since BG56 no network assignment and no network role with `is_admin`
reaches a site host, because only network accounts hold them and they do not
sign in there; the network's implicit roles still add the network only
grants they hold (`use ai`) on every site (V5). Part S2 ends that: a network
only permission the operator lets a site use is granted by the operator to
that site's own role, so it moves with the site. Operators act on a site
from the main site and the CLI. The network's plugin seeded roles are
copied into each site at creation (S4).

**Replaced in part 8 (BG4i).** The first version of this section planned a
fixed `role` column (`owner`, `author`, `moderator`) on `user_tenant`, checked
beside every permission check. Jeremy ruled against it on 2026-12-02: it is a
second role system beside the one every permission check and group type
already use, and a group type, which maps site roles by name, could never
name it, so a group could not say "authors of this site" and a site owner
could never bypass group rules on their own site. There is one role system,
with roles and assignments optionally scoped to a site:

- **An account belongs to one tenant (BG56).** `users.tenant_id` names a site
  or the default tenant (the main site). An account signs in on its
  own tenant's host only, a session from another host is signed out there, and
  a name or an address is unique within a tenant, not across the install: two
  sites may each have a `jeremy`, and they are two accounts. Every id stays a
  UUID and a site's accounts point only at rows of that site, so a site can
  move to another install with its accounts. The network's administrators
  (the `administrator` role and other roles assigned network wide in `user_roles`) are default
  tenant accounts: they administer sites from the network host and the CLI,
  and do not sign in on a site's host. A site's people hold its roles through
  `user_tenant_role`. Triggers keep it so: a network role is assigned to a
  default tenant account only, a membership or site role to an account of that
  site only, and an item, revision or comment names an author of its own
  tenant (the anonymous account excepted). This replaces the first design,
  which left `users` global.
- A role is the network's (`roles.tenant_id` NULL, every row before part 8)
  or one site's own. A site's role is an ordinary role: `role_permissions`
  rows, the same permission names, the same checks. Its name on the site is
  `roles.local_name`; `roles.name` holds `<local_name>@<tenant id>` as a
  storage key, because `roles (name)` is the key every plugin migration's
  `ON CONFLICT (name)` names and must stay unique (a key of name per tenant,
  as first planned, breaks every such migration). Each site's names are
  unique among its own; two sites each have an `author`.
- An assignment is network wide (`user_roles`, unchanged, every row before
  part 8) or on one site (`user_tenant_role (user_id, tenant_id, role_id)`,
  which needs the user's `user_tenant` membership and goes with it). A site
  role is assigned on its own site only and never network wide; two triggers
  refuse either, whatever writes the row, and only a site's own roles are
  assigned on it (a network role is the network's, assigned network wide).
  Sites created before part 8 get the seeded roles from the migration, and
  their members, each the site's creator, hold `owner`. Keeping site assignments out of `user_roles` (rather
  than widening its key with a nullable `tenant_id`) means every path that
  is not on a site, a single site above all, reads exactly the statements it
  always did, and the previous release never sees a site assignment.
- **Effective roles.** A user's roles on a request are their network wide
  assignments plus their assignments on the request's site, nothing else.
  `PermissionService` loads both into the one cache entry per (site, user)
  it already keeps (part 4), invalidated by the same `Permissions`
  generation, so a warm request costs no query and the anonymous read path
  never queries for roles at all. Every permission check (item access,
  Gather, comments, `tap_item_access` plugins through the context they are
  given) reads the context built from that entry, and so does the group
  rule: its `site_roles` are the context's role names and `bypass group
  access` its permission, so group types map to site roles by name with no
  change to the group rule. Outside a site (a single site, the main site,
  the CLI) nothing beyond the network wide assignments is read. Network
  settings that name roles (the per-user rate limit) read the network wide
  roles alone, so a site role named like a network role is never mistaken
  for it there.
- **The implicit roles are the site's own (BG52b).** On a site's own host
  a visitor who is not signed in holds the site's `anonymous user` role and
  every signed in account its `authenticated user` role, two ordinary site roles assigned to
  nobody, in place of the network's roles of those names. So a site decides
  what outsiders may do on it: taking `access content` from both closes its
  published items (the access rule's step 4 opens a published item to anyone
  holding `access content`, and on this site nobody outside its roles does)
  without touching any other site. A network only permission cannot be held
  by a site role, so the network's two roles still grant those on
  every site; only what a site role may hold moves. An account's own network
  roles still apply on every site, and a network role's `is_admin` grants nothing on a site's host (BG94). The site's
  `authenticated user` role is read in the statement that reads the
  account's assignments on the site, and its `anonymous user` role in the
  one statement that read the network's for the anonymous visitor, so a load
  costs the statements it always did and a warm request none; the cache key
  stays (site, user). The main site, `header` mode and a single site read
  the network's two roles exactly as before. The database seeds both
  whenever a row is inserted into `tenant` (a trigger, so a site the
  previous release creates during a rolling upgrade gets them too), each
  holding what the network's role of that name grants at that moment that a
  site role may hold, so the site behaves as before until a grant is removed
  (`services::site_roles::remove_permissions`, which also purges the edge
  cache). The migration `20261231002100_blog_implicit_roles` adds the
  trigger and seeds every existing site the same way. A role of either name
  a site already had is kept and added to, and from the upgrade on it is
  held by everyone on the site's host, no longer by its members alone. A
  network role holding the storage name a site role needs
  (`anonymous user@<site id>`) stops the insert with an error rather than
  leaving the site without the role.
- **Seeded roles.** `trovato site create` seeds `owner` with `is_admin`, so
  its holders administer the site (B656; the paragraph after this one). It
  also lists permissions, for the checks that read what a role lists
  (everything on the site's content, its categories, comments, redirects and groups, `bypass
  group access`, `administer site members`, `administer site settings` for
  the site's own settings (BG146), `administer site tiles` for its own tiles
  (BG151), `administer site menus` for its own menus (BG79), `view site audit
  trail` for its own audit trail (S26), and `administer site group
  types` for the site's own group types (BG65); not `administer group
  types`, which stays network only because a network group type reaches every
  site). `author` (`create {type} content` for each network content type there
  is at that moment, edit and delete and publish their own, comments) and `moderator`
  (moderate comments) are seeded beside it, and `owner` is assigned to the
  owner. A site adds its own roles, or permissions to one, through
  `services::site_roles::add_role`.
- **A site's administrator (B656).** `PermissionService` marks a user as
  `site_admin` when the administrator role they hold is the site's own. There
  `UserContext::can` answers yes to everything but
  `models::role::NETWORK_ONLY_PERMISSIONS`, on that site's host alone.
  `is_admin()` is true for them, so a check that means "administrator of the
  network" asks `is_network_admin()` (or `PermissionService::is_administrator`),
  and one that means "of this site" must read rows of that site only. A check
  asks `can`, not `has_permission`, which reads the stored list and misses an
  administrator. Only the `owner` role has the setting: no screen, tool or
  command of a site gives it to another, and nothing is given to or taken from
  `owner` (`site_roles::refuse_owner_grants`).
- **Network only permissions.** No site role ever reaches the network's
  shared definitions (item types, gathers and text formats, plugins, access
  rules), the network's accounts, an unfiltered text format, or
  theme and template editing, whatever it is named:
  `models::role::NETWORK_ONLY_PERMISSIONS` (and every `use <format>` beyond
  a short allowlist) is refused when granted to a site role and dropped from
  what any assignment on a site grants when it is read. `administer group
  types` is one of them: a network group type reaches every site. Its site
  counterpart, `administer site group types`, opens a site's own group types
  on the site's host; there a gate a plugin declared on `administer group
  types` (the `trovato_groups` type screens and their admin link) is decided
  by the counterpart (`models::role::SITE_COUNTERPARTS`; every gate asks `holds_here`).
- **Members.** `services::site_roles::add_member` adds an account by its
  exact username or email with one or more of the site's roles; it answers
  the same, from the same statements, whether or not the account exists.
  `list_members` reads the site's `user_tenant` rows, never the network's
  account list.
- **People (BG138).** On a site's own host `/admin/people` is the site's, for
  holders of `administer site members`
  (`services::people::permission_here`): the same screens and services as the
  network's, scoped to the site's accounts and offering the site's own roles
  (`RoleService::offered`, never `anonymous`, `authenticated` or `system`).
  `administer users` and `access user profiles` stay network only, so no site
  role reaches the network's accounts or another site's: each answers as an
  account that does not exist. There a site always keeps one active holder of
  `owner` (`site_roles::OwnerGuard`), taken under an advisory lock so two
  owners cannot remove each other at once. The network host, the CLI, an
  import and an erasure replay are not held to that, as they are how a site
  with no owner is repaired.
- **Roles (BG145).** `/admin/people/roles` and `/admin/people/permissions` are
  the site's too, for the same permission, over the site's own roles and with
  one page a role in place of the network's grid. The tools `role_list`,
  `role_create`, `role_update`, `role_permissions_set` and `role_delete` hold
  the rules for the screens and for MCP, and `services::site_roles` the
  refusals the command line shares. A role of the network or of another site
  answers as one that does not exist, nobody grants what they do not hold, and
  the every permission setting is not known on a site.
- **Sign in locks.** A lock is on what was typed, in the site it was typed on.
  `LockoutService::clear_account` clears an account's locks by its username
  and its address in the account's own site: for Unlock on the People screens,
  `trovato user unlock --site`, and every way of setting a password. The same
  name on another site keeps its lock.

### Startup-only routers

`build_gather_route_router` and `build_feed_router` (`main.rs:374-378`) are
rebuilt, not looked up per request: a `CacheKind::Gather` generation bump
(already fired by `GatherService::reload_from_db` today) additionally
triggers a rebuild of these two routers behind the same `ArcSwap` pattern
used for the host map, swapped into the `fallback` handler's router
reference (`shared_router`, `main.rs:390`) rather than the axum `Router`
itself, since axum routers are immutable once built. This keeps the hot path
allocation-free — a normal request reads the current `Arc` once, same as
today; only a rebuild (on a gather/feed config change, which is rare) pays
the router-construction cost. `build_plugin_api_router` and the menu registry
follow the same pattern. This is the mechanism BL-134 and BL-121 both need;
building it once here closes both rows.

**Amended in part 5 (BG4g).** Built as `routes::live::LiveRoutes`, behind a
`parking_lot::RwLock`, not `arc-swap`, for the reason the domain directory
gives (no new dependency; an uncontended read costs the same). It holds
gather routes, feeds, plugin API routes and owned vocabulary routes. The
menu registry itself is still read at startup (plugins declare their menus
when they load); the plugin API routes built from it are rebuilt with the
rest. The rebuild is driven by the gather registry rather than by the bump
alone: `GatherService` calls it after every write on this server (so the
writing server serves the new route before the write returns) and after
every reload (a bump from another server, the periodic reload), and a
fingerprint of the definitions skips a rebuild when nothing changed. The
dynamic routes moved out of the kernel router into its fallback: a kernel
route now wins over a gather route at the same path, where the merge used
to panic at boot, and an overlap among the dynamic routes keeps the
previous set and logs the error instead of panicking. Per site: see
"Uniqueness per site" for the site's own gathers each site's router adds.

### Disabling a site

A `tenant.status = false` row (column already exists) makes the host-mode
resolver still match the hostname (so the tenant is still identified,
not 404) but the route layer returns `503` with a plain "not available" page
for any request whose session does not belong to that site's owner/author
set — checked once, right after tenant resolution, before any content
lookup. The site's own members can still log in and read (not list
publicly) their content, per the prompt's explicit requirement, by checking
`user_tenant` membership for the authenticated session before the 503
short-circuit applies. This is the one path billing pauses and abuse
suspensions reuse later — deliberately just a boolean flip on `tenant.status`
plus the one gate, no new column, no new state machine, so a later run adds
a *reason* field without changing this gate's shape.

**Built in part 8 (BG4i).** The gate is
`middleware::tenant::refuse_on_disabled_site`, called first by the
maintenance layer (`check_maintenance`), which already answers a site wide
503: inside the session layer (it reads the session's user) and outside
every handler, before any content lookup. Tenant resolution runs outside
the session layer, so the gate cannot sit right beside it; a layer of its
own was tried and pushed a deep test's future past its stack in debug
builds, so it shares the maintenance layer, which costs no layer of its own.
It reads the domain directory only: a reload loads the disabled
sites and their active members with the hostnames, so the gate costs no
query, and a disable, enable or membership change bumps
`CacheKind::TenantDomains`. A member is any active `user_tenant` row of the
site, whatever their roles. Exactly the sign in routes (`/user/login`,
`/user/login/json`, `/user/login/verify`, the passkey login pair, an external provider's start and
callback), sign out and `/static/` stay reachable, or a member could never
sign in on the site's own host, where its session cookie lives; never a
prefix, so nothing else stored under them (an owner's redirect) answers.
These are account routes, which no redirect or alias may take. Every other path
answers a bare `503` "not available" (never `410`), not drawn in the site's
theme. Each disabled site's entry is a struct, so a reason is one more
field.

### Creating a site

**Amended by BG57.** Creating a site also copies the templates and the
plugin seeded roles into it (S4) and the network's categories (S8). Its
owner is an account of the new site (BG56).

One service function, `TenantService::create_site(machine_name, owner_user_id,
custom_domain: Option<String>)`, called from both:
- `trovato site create <machine_name> --owner <user> [--domain <host>]` (CLI,
  new subcommand).
- A new admin screen (`/admin/network/sites`, site-wide-administrator only).

Both go through the same function so there is exactly one code path that
inserts the `tenant` row, the `tenant_domain` row(s), the `user_tenant` row
for the owner, the site's seeded roles and the owner's `owner` assignment
(part 8: `user_tenant_role`, not a column), and bumps the
`CacheKind::TenantDomains` generation (and `CacheKind::Gather` if the new
site needs its own feed route) — "live without a restart" falls out of
reusing the generation-bump/rebuild mechanism above rather than being a
separate guarantee to maintain.

### Signup (after 1.0)

Signup lives on the main site and is by invite. An invite request form at
`/invite` comes first; signup itself follows after 1.0 and ends in
`create_site` with the new account as the site's owner. `/invite` and
`/signup` are kept free on the main site for them: on `main` at BG44
nothing routes either (the only near names are the groups plugin's
`/group/{id}/invite` and account registration at `/user/register`). Until
then the network front page's two "Request an invite" buttons
(`deploy/network-site/config`) are the place that later form takes
over. Nothing for this is built yet: no form, route, table or setting.

## What this design chose not to build (named explicitly)

**Amended by BG57.** Two of these are reversed: per site custom themes are
built as a site's own child theme stored as its data (S18, S19), and per
tenant cache invalidation is reopened (S24, BG62).

- Self-service custom domains with DNS proof — backlog, per the prompt.
- Dropping the default on every scoped column in this same change — ordered
  as explicit follow-up after every call site is migrated and tested, to
  avoid a single commit that is both the scoping change and a breaking
  default change at once.
- A second WebAuthn ceremony for custom domains — documented limitation.
- A per-tenant row cap or quota enforcement — abuse handling is out of scope
  for this run by the prompt's own text. (The `RedirectCache`'s cap, once
  shared without a per-site carve-out, gives each site a share since BG66a.)

None of the above breaks the frozen plugin API (all SDK-facing changes are
additive fields) or weakens an existing security check, so this design
proceeds to the size-check split below rather than stopping to report.

## Size check / parts

**BG57.** Parts 1 to 11 below are built. The work that makes every site self
contained is the "Self contained part plan" (S1 to S31) near the top of this
document.

The work runs as eleven parts (first planned as eight; groups, per site
definitions and per site plugins were split out as their own parts). Part 1
is on `main`; the others follow it in order, each standing alone behind
`TENANT_RESOLUTION_METHOD=host`.

1. **Resolution, domains and per-site settings** (landed, BG4c):
   `TenantResolution::Host`, the `tenant_domain` table, service and CLI
   create, the `site_config` composite key migration, the reserved-path
   check, `/user` added to `check_redirect`'s skip list, the
   main site host exemption and the certificate-authorization
   endpoint. No cache-key or role change. A single-site install's
   behaviour changes in one place only, the reserved paths: a new redirect
   or alias at a kernel path is refused, and a stored redirect from `/user`
   or `/user/...` is no longer followed (narrowed by B426 to the kernel's
   account routes). Per-site `SITE_URL`, first planned
   here, moved to part 5. Per-site settings are stored and readable;
   rendering a site's own name and slogan waits for part 5, which
   makes page building read the request's site.
2. **Items, revisions, comments, categories and gathers scoped by site, with
   the isolation test suite** (landed, BG4d; see "What part 2 built").
3. Aliases, redirects, files, menu links and tiles scoped by site.
4. In-process and Redis caches, plugin cache keys and variables, queue and
   cron jobs scoped by site.
5. Per-site address, feeds, sitemap, canonical links and the
   startup-built routers.
6. Search and its tables scoped by site (landed, BG4h; see "What part 6 built").
7. Groups per site (landed, BG4k; see "What part 7 built").
8. Site roles, group role mapping to them, per site `bypass group access`
   and disabling a site (landed, BG4i; see "What part 8 built").
9. The admin screen, the route coverage test, screenshots and the benchmark
   (landed, BG4j, titled part 11; see "What part 11 built").
10. Per site item types, gather definitions and text formats (BG4l).
11. Per site plugin enabling (landed, BG4m, titled part 10 because it
    landed before BG4j; see "What part 10 built").

## What this run built

The BG4-2 run produced this design doc and the inventory, and built no code.
BG4b built part 1 (resolution, domains and per-site settings) against
`origin/main` at `44458dcd`, after re-verifying every fact in "Problem
statement recheck" (every tenancy-relevant path, `site_config.rs`,
`middleware/tenant.rs`, `middleware/redirect.rs`, `tenant.rs` and
`plugins/trovato_redirects/`, was unchanged since the recheck, so it held
without amendment). BG4c merged that work onto current `main`, renamed its
two migrations to sort after `main`'s newest, added the two tests part 1
still owed (a site's `env:NAME` setting is returned literally; a redirect or
alias source of `/it/user/login` or `/search` is refused at write time) and
landed it. Per-site `SITE_URL`, first planned for part 1, moved to part 5.
Part 2 has since landed (see "What part 2 built (BG4d)"); parts 3 to 8 are
not started; see "Left for a follow-up part" at the end.

**Built, tested and passing:**

- `TenantResolution::Host`, wired into both `main.rs`'s and the integration
  test harness's middleware stack (it was exported but never layered on
  either before this run). Host normalisation (lowercase, port and trailing
  dot stripped, IDNA-folded) reuses `url::Host::parse`, already a
  transitive dependency via the `url` crate's own use of `idna`, rather
  than adding a new crate for IDNA, which the design's wording ("the `idna`
  crate, the one new dependency this design needs") assumed was necessary
  without checking; it was not, so this run adds no new dependency at all.
- The `tenant_domain` table, its model, and an in-memory
  `TenantDirectory` (`middleware::tenant`) read by host-mode resolution and
  rebuilt on a `CacheKind::TenantDomains` bump, the design's `ArcSwap`
  became a `parking_lot::RwLock<Arc<HashMap<..>>>` instead, for the same
  reason as the IDNA crate: `arc-swap` is not a workspace dependency today
  (only a transitive one), and a `parking_lot` read lock's uncontended path
  costs the same in practice. Noted here as a implementation substitution,
  not a design change, the read path is still lock-light and allocation-free.
- `NETWORK_HOST`, `BASE_DOMAIN` and `DOMAIN_CHECK_SECRET` settings; the
  `GET /_tenant/domain-allowed` certificate-authorization endpoint, gated by
  `routes::health::is_operator` (loopback-or-bearer-token), reusing the same
  gate `/metrics` already uses rather than inventing a new header scheme.
- `site_config`'s composite `(tenant_id, key)` primary key, `SiteConfig::
  set_for_tenant`/`get_resolved_for_tenant` (the latter never resolving
  `env:`/`literal:` for a non-default tenant), and every other call site that
  used to read or write the table unscoped (`config_storage/direct.rs`'s
  variable load/save/delete/list, `SiteConfig::delete`/`all`) pinned
  explicitly to the default tenant, a correctness fix the composite key
  requires, since an unfiltered `WHERE key = $1` now matches every tenant's
  row for that key, not just the network's.
- `services::reserved_path::is_reserved`: an explicit reserved-prefix list
  (`/user`, `/admin`, `/api`, `/static`, `/files`, `/file`, `/install`,
  `/oauth`, `/health`, `/search`, `/cron`, `/_tenant`), checked as written
  and again with a leading language prefix stripped, but only when that
  prefix names a language of the site (one `language` lookup on a write, as
  the language middleware strips only known languages), so `/tv/search` on
  a site with no `tv` language stays an ordinary path. Wired into
  `Redirect::create`/`update` and `UrlAliasService::create`, `update` and
  `set_for_item` (the item form's alias field); the admin redirect and alias
  forms show a refusal as a form error. Operator-only writers (`trovato
  import`, config import, pathauto, gather's canonical redirects) do not
  call it. This is a reduction from the design's "the full set of
  registered route paths": there is no index a plain function can query
  without a `Router` reference, and building one is exactly the
  "Startup-only routers" work of part 5. `/user` is also added to
  `check_redirect`'s skip list itself (as `/user` or `/user/...`), closing
  the named phishing hole directly (a stored redirect source of
  `/user/login` can no longer win over the real login route).
  B426 narrowed both halves to the kernel's own account routes
  (`routes::account`, the table the router serves them from): a stored
  redirect from any other path under `/user/`, such as an imported
  `/user/1`, is served again and may be written, and the importer refuses
  an account route too.
- `services::tenant_service::create_site`, and `trovato site create
  <machine_name> --owner <user> [--domain <host>]` calling it, live without
  a restart, by reusing the existing cache-generation-bump mechanism
  (`bump_from_cli`, the same pattern `user role-add` already uses).
  `tenant_domain` is added to `db_policy::PROTECTED_TABLES`, alongside
  `site_config` and `user_tenant`, so no plugin reaches it through raw SQL.
- Tests: `crates/kernel/src/middleware/tenant.rs`'s own unit tests (strategy
  parsing, path exemption, an empty directory), `services::reserved_path`'s
  unit tests, `services::tenant_service`'s machine-name validation, and a new
  integration suite, `crates/kernel/tests/tenant_host_resolution_test.rs`:
  unknown host → 404 before the route runs, a missing `Host` header → 404,
  the main site's configured host passes with no `tenant_domain` row at all, a
  seeded site hostname resolves (and survives uppercasing, a trailing dot,
  and an explicit port), and removing a domain plus bumping the generation
  closes it again. `/metrics` is the probe throughout: not exempt from host
  resolution (unlike `/health`), and a deterministic `200` for a loopback
  caller once past it, so whether a request reaches the route handler at all
  is exactly what each case tests. BG4c added: a browser on an unknown host
  gets the same bare `404` (never the network's themed error page), only
  `/_tenant/domain-allowed` is exempt (not all of `/_tenant/`), reserved
  site names and custom domains are refused, a site's `env:` value comes
  back literally, and a reserved redirect or alias source is refused at
  write time (service, item form and admin form) while `/user/login` still
  serves its login page.
- Host resolution runs outside the session, authentication, rate-limit and
  error-page layers, so an unknown host's `404` is bare whatever credentials
  or method it brings; only a `GET` or `HEAD` of an exempt path skips the
  lookup. A lookup allocates nothing (`TenantContext` holds `Arc<str>`), and
  a `Host` already in normalised form is looked up as borrowed. Besides the
  `CacheKind::TenantDomains` bump, the directory reloads every minute, so a
  bump missed at startup or a failed reload cannot leave a removed domain
  routed. The certificate check's bearer secret is an operator token the
  API token middleware leaves alone, as for `/metrics`, and a non-clean
  `/?q=user/...` link reaches the real route like `/user/...` does.
  `NETWORK_HOST` and `BASE_DOMAIN` are normalised exactly as a request's
  `Host` is.

**Left for a follow-up part**, named explicitly rather than silently dropped:

- **Parts 2 to 8**, listed in "Size check / parts" above. Part 2 has since
  landed (below); until parts 3 to 8 land, the tables and caches they name
  are still shared across every site on one install. The operator guide
  (`docs/deployment/hosted-tenancy.md`) says this plainly, so `host` mode is
  not mistaken for a finished isolation guarantee. The CLI is the only way
  to create a site until part 8 adds the admin screen.
- **`idna`/punycode round-trip edge cases** beyond `url::Host::parse`'s own
  behaviour (deliberately not re-tested here: that crate's own test suite
  covers IDNA normalisation; this run tests only that the kernel calls it and
  acts on the result).

## What part 2 built (BG4d)

Re-verified against `main` first: `models/item.rs` never read `tenant_id`,
every insert landed on the main site through the column default, and
`GatherQueryBuilder::with_tenant` still had no caller, as the run prompt
said. One fact differed: `category_tag_hierarchy` had no `tenant_id`, and
this part adds it (migration `20261220000201`, existing rows on the default
tenant).

**How the request's site reaches the models.** `resolve_tenant` runs every
`host` mode request inside a `tenant_scope::Scope` (a tokio task local
holding the resolved tenant and whether the host is the main site's), and
the item, revision, comment and category models and the gather service read
it from there. Threading a tenant argument through every one of the few
hundred callers, and through the frozen plugin API, was the alternative; the
task local reaches every caller inside the request with no signature change.
Outside a `host` mode request there is no scope: nothing is filtered and a
write stores the default tenant, so `default` and `header` mode installs run
exactly the statements they ran before, and code with no request (CLI, cron,
import, a task spawned off a request) keeps the default tenant until part 4
gives jobs a tenant.

- **Reads** filter by the scope inside the statement that already runs (an
  extra `AND tenant_id = '...'` condition, the UUID written into the text
  since it cannot carry request input), so no query is added. A point load
  of another site's item, revision, comment, vocabulary or tag answers "not
  found", and so does every route built on it (page, JSON API, edit form and
  save, revision list, preview and revert, comment list, post, edit and
  permalink, tag and vocabulary API).
- **Writes** store the request's site: an item through its insert, a
  revision, comment or hierarchy row through its parent's `tenant_id` in the
  same statement, so a revision of a site item made by cron still lands on
  that site. Updates and deletes carry the same filter, so even a caller
  that skipped the load cannot touch another site's row.
- **Vocabularies and stages.** A vocabulary (`category`) of the default
  tenant was shared by every site until S8; since then each site has its own
  and reads no other ("What S8 built"). Tags
  are always per site, except, until S9, the workflow stages (tags of the `stages`
  vocabulary), which every site shares.
- **Caches keyed by id alone** were the one place a filter in SQL was not
  enough: the item cache now keeps each item's site beside it and checks it
  on every read, and the category service's vocabulary and tag list caches
  key by site in `host` mode (unchanged keys outside it).

- **Gathers** over a per site table add the request's site to the base
  table and to every join onto another per site table (the join condition,
  not the `WHERE`, so a left join to another site's row comes back empty
  rather than dropping the row). A gather over `audit_log` lists the site's
  own rows on a site host (S26); before S26 the table named no site, and
  neither the gather nor `/admin/reports/audit` was served there.
  `GET /api/v1/query/{id}/execute` now answers `404` for a gather it does
  not know, or one not served on this host, as `GET /api/v1/query/{id}`
  already did (it answered `500` before).
- **Network wide writes refused on a site host** (until S9, which gave each
  site its own stages): publishing a stage, and
  creating, renaming or deleting a stage or a tag of the `stages`
  vocabulary, run from the main site only, since they move or change
  every site's content at once. A new tag is checked against a vocabulary
  the site can see in the same insert, and a parent must be a tag of the
  same site.
- **Joins from a shared base table** (a redirect, a record) onto a per site
  table reach the request's site's rows only (and the network's
  vocabularies and the workflow stages, which every site sees). A
  `network_wide` definition run directly on a site host, not through the
  registry, is refused as an unknown gather would be.
- **Shared things a site sees but does not own** (the network's
  vocabularies, the workflow stages): an update from a site host changes
  nothing and reports nothing updated, a stage cannot be re-parented there,
  and expanding a tag for a gather filter walks only the site's own tree. A
  parent that does not exist or is another site's is refused and the
  hierarchy left as it was (in every mode). A comment or forward revision is
  written only on an item the request's site can see.
- **Plugin SQL** names no tenant, so the kernel adds the site: on a site host a
  plugin's structured call and raw statement over a per site table are scoped
  to the site (BG54a, BG54b; they were refused with `table-not-declared` until
  then).
  Default mode, cron, the CLI and the main site are unchanged.
- **Caches:** a cached item of another site answers "not found" without a
  database read. A tag write still clears every site's tag lists: the
  cache generation bump that tells the other servers clears the whole kind
  everywhere, the writing server included, so per site invalidation needs
  per site generations (caches are part 4).
- **Work that outlives the request handler** keeps the scope: the
  assistant's streamed reply (`tenant_scope::scoped_stream`) re-enters it on
  every poll, since the body is polled after the middleware returned.

**Left for later parts, named:** URL aliases, redirects, files, menus and
tiles (part 3, built: see "What part 3 built"); caches, plugin storage (`host/db.rs` raw SQL from plugins,
including the in-tree `trovato_book`, `trovato_series` and
`trovato_scheduled_publishing`, refused on a site host until then) and jobs
(part 4); feeds, the sitemap and
the startup-built routers (part 5); search (part 6); roles (part 7). Record
gathers over plugin tables (which carry no `tenant_id`) are not filtered,
the audit log gains a `tenant_id` only in a later part, and stage publishing
per site is not built (it is refused on a site host instead); all are listed
in the pull request as open findings.


## What part 3 built (BG4e)

Re-verified against `main` first. The recheck matched the design for
`url_alias` (unique on `(alias, language, stage_id)`, `tenant_id` unread),
`redirect` (no `tenant_id`; the cache key `(source, language)`) and
`menu_link` and `tile` (`tenant_id` unread). It differed in three places:

- `FileService::upload` passed `None` as the tenant and so stored no tenant
  at all: `store` never wrote `file_managed.tenant_id` (every file stayed on
  the default tenant through the column default) and used the tenant only to
  pick the storage URI prefix. It now stores the request's site.
- `file_managed` rows with no matching row were served as "unmanaged" files,
  so simply filtering the row lookup by site would have turned another
  site's file into an unmanaged one and served it. The access check
  (`ItemService::file_access`) still finds the row, whatever site it is on,
  and answers `Denied` for a site the request is not on, which every serving
  route already turns into the same `404` a missing file gets.
- `menu_link` had one unique index on `(path, menu_name, stage_id)` that
  two sites would collide on; `tile` has no uniqueness over its machine name
  (the index was dropped with its column when stages moved to tags).

**What changed.**

- `url_alias`: migration `20261225000101` makes the unique key
  `(tenant_id, alias, language, stage_id)`. Every read, update and delete
  in `models/url_alias.rs` carries the request's site in the statement that
  already ran (no statement added), a create stores it, and `pathauto`'s
  "is this alias taken" check looks at the site's own aliases. Config
  import's `ON CONFLICT` names the new key, and so do the two plugin seeds
  (`trovato_media`, `trovato_blog`) that named the old one.
- `redirect` (the `trovato_redirects` plugin): its migration `004` adds
  `tenant_id` (existing rows on the default tenant), deletes only the older
  of any two rows that already shared a source and language (the lookup
  never returned them: it takes the newest) and makes
  `(tenant_id, source, language)` unique (a constraint, so config import
  re-keys a colliding row; a redirect written twice with one source and
  language is refused now, where it was stored behind the newer one).
  `RedirectCache` is keyed
  `(tenant_id, source, language)`; the 10,000 entry cap is one cap for
  every site, of which each holds at most a fifth since BG66a.
- Files: migration `20261225000102` adds `file_reference.tenant_id`, a table
  `item_reference` has replaced since (BG15 part 6b)
  (backfilled from the item; a stored reference from an item to a file of
  another site is deleted, and the media listing counts only items of the
  file's own site as vouching for it). Reads, listings, counts, updates and deletes of
  `file_managed` filter by site; a file of another site is never servable,
  not even to an administrator. A write that names one (by path or by a
  File field id) is not refused, since a refusal would tell the writer the
  file exists: the reference insert skips it, as it skips a file that does
  not exist, and the write's permission check treats it as absent. The
  accessibility report and the menu list counts read the site's own rows
  only.
- Menu links and tiles: reads and writes filter by site; migration
  `20261225000103` makes the menu link key `(tenant_id, path, menu_name,
  stage_id)`; the config menu cache is keyed by site.
- Writes that run on the main site or outside any site (stage publish
  and discard, config import, the CLI) keep each row on the site it is on,
  never the writer's: a file reference takes its item's site (and only a
  file of that site), a stage's menu link deletes reach any site's link,
  as its alias statements always did, a stored file keeps the site of the
  row it updates, and config import saves an alias already stored under its
  id on that alias's site. A redirect row exported before redirects named a
  site re-keys against the main site's row.
- The redirect and menu caches are keyed by the request's scope (`None`
  outside one), so an unfiltered lookup never fills the main site's
  entry. A redirect source and language the site already has is answered
  on the admin form as a form error, from the write's own unique constraint
  (no lookup first).
- An alias path is one site's: a stage publish that deletes an item deletes
  the menu links to its aliases on the item's site only, and clearing an
  item's aliases on its stage clears that site's.

**Left for the startup router part.** `MenuRegistry` is built once at
startup from the plugins' menu declarations, with no site; it holds the
network's own routes and nothing per site, so it needed no change. Site menu
links are read per request from `menu_link` through the (now site keyed)
cache. Routers a plugin builds at startup remain the network's. Also not
done here, by the task's scope: the sitemap's own `url_alias` read, the stage
publish statements over `url_alias` and `menu_link`, and the nightly
temporary file cleanup run across every site's rows by design (it has no
request).

## What part 4 built (BG4f)

Re-verified against `main` first. The recheck differed from the design in
these places, and the code was followed:

- Part 2 had already tenant qualified some caches, as strings: the category
  and tag list caches (`"{tenant}/{category}"`) and the gather distinct
  values cache (`"{tenant}::{type}::{field}"`), and part 3 keyed the
  navigation menu cache by `(Option<tenant>, stage, language)`.
- The item cache is keyed by item id, which is globally unique; part 2 made
  it store the row's tenant beside the item and answer only where the
  request admits that tenant. Keying it `(tenant, id)` would only store the
  same item twice, so it stays as part 2 left it.
- `config_revision` has no writer in the kernel today; its only readers are
  the stage publish snapshot's staged config, the Live revisions of the
  staged entities and the other stages' touches of them.
- The queue is `plugin_queue`, shared by plugin jobs and the kernel's native
  embed jobs; `ClaimedJob` is in `cron/mod.rs`. Plugin timers
  (`scheduled_timer`) are a second job table, unique per `(owner, name)`.

**What changed.**

- In-process caches are keyed `(Option<tenant>, existing key)`, the tenant
  being `tenant_scope::tenant()` (`None` outside a `host` request, so a
  single site uses one key per entry as before): the permission cache
  (`invalidate_user` now drops every site's entry of the user), the field
  access cache (a plugin's field rules may read its per site variables), the
  category and tag list caches, the gather distinct values cache and the
  gather outbound alias cache, which part 3 had left keyed by query id
  alone while the alias it caches is per site. `CacheKind::bump` stays a
  whole kind bump, as designed.
- The plugin cache keys and tags are `plugin:{tenant}:{plugin}:{bin}:{key}`
  on a site and today's `plugin:{plugin}:{bin}:{key}` on the default tenant
  and outside a scope (`host::plugin_cache_key`, unit tested byte for
  byte). Plugin variables are read with `SiteConfig::get_for_tenant` and
  written with `set_for_tenant` for `tenant_scope::write_tenant()`, so the
  default tenant runs the same single statement as before.
- Jobs: migration `20261225000104` adds `plugin_queue.tenant_id` (nullable,
  `NULL` network wide, cascading on site delete) and
  `config_revision.tenant_id` (existing rows on the default tenant). The
  one job insert stores `tenant_scope::job_tenant()`: the request's site,
  or `NULL` on the main site and outside a scope. `EmbedJobPayload`
  gains `tenant_id: Option<Uuid>`, left out of the payload when `None`.
  The claim returns the row's tenant in `ClaimedJob`, and both the plugin
  worker dispatch and the native embed job run inside
  `tenant_scope::for_job`, the site's scope, so every model read and write
  and every plugin host call the job makes is that site's.
- `config_revision` reads in the stage snapshot are limited, inside a
  `host` request, to revisions of the request's site; outside one the
  statements are unchanged.
- `SiteConfig::get_for_tenant` reads a site's value with the network's as
  fallback in one statement (the site's row ordered first), so a plugin
  variable a site inherits costs what it costs a single site, which keeps
  its own single key statement.
- `plugin_queue` and `config_revision` name their site but are no plugin's
  to read by site: a plugin's own SQL over them is refused on a site host
  (`tenant_scope::SITE_TAGGED_TABLES`), as over the per site tables. The
  dead-letter queue endpoints list, requeue and delete only the request's
  site's jobs on a site's own host; the main site and a single site see
  every job, as before.

**Left for later.** Plugin timers stay network wide: making them per site
means replacing their `(owner, name)` unique constraint, which the
previous release's `ON CONFLICT (owner, name)` needs, so it is an expand in
one release and a contract in the next. A queued site job claimed by a
server still on the previous release (a rolling deploy, a rollback) runs
network wide. `tap_cron` and the kernel's own cron tasks run
network wide, and the search index queue is the search part's. (Imports
and the CLI wrote to the main site then; the content importer takes
`--site` since B458, and config import and export since BG43a.)

## What part 5 built (BG4g)

Re-verified against `main` first. The recheck differed from the design in
these places, and the code was followed (each amended above):

- The domain directory is a `parking_lot::RwLock`, not an `ArcSwap`; the
  router swap uses the same.
- The WebAuthn relying party is `SITE_URL`'s host with an exact origin, so
  passkeys work on the main site only.
- Gather definitions are shared, so a route a site adds could not be that
  site's alone without an owner: `gather_query.tenant_id` is added.
- The sitemap listed every site's items and aliases: its two statements
  now carry the request's site filter (nothing outside a `host` scope, so a
  single site's statements are unchanged).
- `SITE_URL` reaches absolute URLs through `RuntimeConfig::site_url` and the
  mail service's copy of it. The inventory, each marked:

| Use | File, function | Scope |
|---|---|---|
| Feed channel, self and entry links | `routes/feed.rs` `serve_feed` | per site |
| Sitemap `<loc>` and alternates | `routes/sitemap.rs` `sitemap_xml` | per site |
| `robots.txt` `Sitemap:` line | `routes/sitemap.rs` `robots_txt` | per site |
| `/llms.txt` | `routes/sitemap.rs` `llms_txt` | per site, its own `llms_txt` only |
| Item page canonical and Open Graph links | `routes/item.rs` (`PageMeta::for_item`) | per site |
| Front page canonical link | `routes/helpers.rs` (`PageMeta::for_path`) | per site |
| Comment notice item link | `routes/comment.rs` `comment_mail_context` | per site |
| Group invitation links | `group/flows.rs` `group_url`, `my_groups_url` | per site (BG39) |
| Account verification, password reset, account admin mail | `routes/auth.rs`, `routes/password_reset.rs`, `routes/admin_user.rs` | per site, address resolved at send (BG39) |
| Plugin mail unsubscribe link and footer | `host/mail.rs` | per site (BG39); the token stays network wide |
| WebAuthn relying party | `state.rs` (`build_webauthn`) | network wide |
| Form action origin kept by `full_html` | `content/filter.rs` `set_site_origin` | network wide: the filter is a process wide function with no directory or site at hand, so on a site an absolute action to its own address is dropped (the safe side); BG39 decided to leave it |
| Boot warning for an unusable `SITE_URL` | `main.rs` (`SiteProblems::log`) | network wide |

**What changed.** `AppState::base_url` gives the request's site its
address from the in-memory directory (`TenantDirectory::address_of`, filled
by the one statement that fills the host map), and every per site use above
reads it; outside a `host` scope and on the main site it is `SITE_URL`
with any trailing slash dropped, exactly what the feeds and sitemap used.
The four startup routers are `routes::live`, rebuilt and swapped as
amended above, with one router per site that owns a gather. Sites may own
gathers (`gather_query.tenant_id`).

A site's own gather whose routes collide with another route in its site's
router is left out of that router and logged; it never stops another
audience's routes from building, nor the server from starting. A site's own
gather that asks for a path a shared gather serves (a route, a feed, its
Atom path) is left out the same way, so a site never takes over a shared
route on its host. In `host` mode no router holds two sites' own gathers.
The checks that refuse a feed path before a gather is saved (the admin form
and `trovato config import`) compare by the same split
(`gather::GatherAudiences`, which `routes::live` builds its audiences from):
a site's own gather only with the shared gathers and that site's own, a
shared gather with every gather, since it is served on every site (BG55). So
two sites may each declare `/rss.xml`, and each serves its own feed there.
The owner compared by is the one the save stores: on a host, the site the
form is saved on (or shared on the main site), whatever id is named,
since a write to a gather another owner holds is refused; for an import, a
stored gather's own owner, otherwise the site `--site` names, or shared. Config
import learns the mode from the install's `TENANT_RESOLUTION_METHOD`, not from
`--site`. Outside `host` mode every gather is compared with every other.
The feed autodiscovery links and the plan argument pages advertise from
(`AppState::feeds`) are settled per audience from the same gathers and
swapped in with the routers, where they used to be settled once at
startup from every gather. A live route's response carries the template
it matched (`routes::live::LiveRoute`), which the request metrics and trace
span read, since outside the kernel router it is only the fallback. The
domain directory publishes its host map and its address map as one
snapshot. `gather_query` joins the tables a plugin's own SQL is refused
over on a site host (`tenant_scope::SITE_TAGGED_TABLES`).

**Left for later.** Group invitation mail and the `full_html` form action
origin still name the network. Passkeys on site hosts. Two sites cannot
each own a gather with the same query id. Because the live routes sit in
the kernel router's fallback: a kernel route with a parameter now answers a
path a static gather or plugin route used to win (`/users/featured`), a
live route at a kernel path with another method gets the kernel's `405`
(putting both in one router would move every kernel route behind the
fallback, where `check_redirect`'s `/user` guard no longer sees the
matched route), and a language prefixed path reaches a gather route before an alias of the
same path. A gather save rebuilds only the saving site's router since
BG66a; a shared gather's save still rebuilds every one.

## What part 6 built (BG4h)

Re-verified against `main` first. The recheck differed from the design in
these places, and the code was followed:

- The keyword search is the kernel's `SearchService::search_with`
  (`search/mod.rs`): one `COUNT(*)` and one ranked page over the same
  predicate since B248, prefix matching (`:*`) since B307, and a third
  statement for the rows a `tap_item_access` plugin decides. It never read
  `tenant_id`. The AI chat's retrieval, the search tool and the JSON
  search reach it too.
- The static index is not a plugin's: the kernel builds one Pagefind bundle
  (`cron/search_index.rs`, `cron/search_update.rs`) into
  `PAGEFIND_OUTPUT_DIR`, with a page ledger, chunk plan, term cache and
  change queue that are each one per install, and serves it at
  `/static/pagefind/` to every host.
- `ai_conversation` has a partial unique index, one open conversation per
  person per scope, that two sites would collide on; and the proposals a
  conversation or a tool call makes (`tool_proposal`) are a table of their
  own, listed at `/admin/proposals`, which the inventory above did not name.
- `item_embeddings` exists only where pgvector is installed.

**What changed.**

- Search: the whole search predicate, the plugin granted rows included, and
  the plugin region statement carry the request's site filter (`AND
  item.tenant_id = ...`, nothing outside a `host` scope). A search on a site
  finds, counts and pages that site's items only, by keyword or prefix, on
  the search page, the JSON search, the AI chat's retrieval and the search
  tool. The filter rides on the statements that already run, and Postgres
  combines the existing `idx_item_tenant_id` with the search GIN index in a
  `BitmapAnd`, so no index was added to `item`.
- Embeddings: migration `20261228000102` adds `item_embeddings.tenant_id`
  (existing rows take their item's site) and an index on `(tenant_id,
  model)`. A stored embedding takes its item's site in the same statement;
  the similarity search (the semantic gather filter) ranks the request's
  site's embeddings only, and the main site's own, except for a network
  wide gather there, which ranks every site's before its `LIMIT`. The embedding status counts and the backfill at
  `/admin/embed` cover the site's own items.
- Statistics: migration `20261228000100` (`_incompatible_`: the previous
  release's flush names the old keys) keys `search_query_daily` by
  `(tenant_id, day, query)` and `search_daily` by `(tenant_id, day)`. A
  search is counted in memory under the request's site and flushed with it;
  a follow-up classification carries its request's scope to the classifier
  task. `/admin/reports/search` reports the request's site's rows only (the
  main site its own). The AI query expansion cache is keyed by site too,
  so a hit never tells one site what another site's visitors searched for.
- Conversations: migration `20261228000101` adds `ai_conversation.tenant_id`
  and makes the open conversation index `(tenant_id, user_id, scope,
  scope_id)`; migration `20261228000103` adds `tool_proposal.tenant_id`. A
  conversation and a proposal are stored on the request's site, and read,
  listed, continued and decided there only. The chat's history in a session
  is kept under a per site key.
- The static index is **off in `host` mode**, as the run allowed when a per
  site bundle could not be built within this part: making it per site means
  a ledger, chunk plan, term cache, change queue and output directory per
  site and a build job per site. Cron does not build it (a warning at
  startup says why), nothing under `/static/pagefind/` is served on any
  host, and the search page renders the server's results without starting
  the browser search. A single site keeps it as before.
- The search tables join `tenant_scope::SITE_TAGGED_TABLES`, so a plugin's
  own SQL over them is refused on a site host.

**Left for later.** A static index per site, as above. The search settings
(type boosts, analytics on or off, retention, the AI settings) stay the
network's. In `host` mode cron empties the search index change queue
rather than draining it, and requests a full rebuild for an install that
later leaves `host` mode. The browser search's facet filters go with the
static index; the server search has none.
The MCP server binary runs its tools outside any site scope. The reindex
of a type recomputes the items of one site, the request's (S11).

## What part 7 built (BG4k)

Re-verified against `main` first (`b5356190` was the check of 2026-12-02;
`71d57f33` the recheck). The recheck differed from the design in these
places, and the code was followed:

- Membership flows (B298c) had landed: `group/flows.rs` writes and reads
  `group_relationship` too (join, request, invite, approve, the members and
  "my groups" lists, `create_content_as`), so the one check had to cover
  it as well as `group/service.rs`.
- The importer writes no group rows: nothing under `crates/kernel/src/import/`
  names a group table or the group service, so there was no importer path
  to hold to a site.
- The in-tree `trovato_groups` plugin reads `group_type`, `group_relationship`
  and `group_stats` with its own SQL for the public directory, a group's
  content tab and its counts.

**What changed.**

- Migration `20261231000100` (`_incompatible_`: the previous release's
  group type save names the old key as its `ON CONFLICT` arbiter) adds
  `group_type.tenant_id` (NULL is a network type, every existing row; a
  site's own type names it, and goes when the site is deleted), replaces the
  `machine_name` key with two partial unique indexes (the network's names,
  and each site's), and adds a trigger refusing a site type that shadows a
  network name or a network type that takes a site's name, under a lock per
  name. It adds `group_relationship.tenant_id` (`NOT NULL`, the default
  tenant by default; existing rows take their group item's site), removes
  any stored link of a group to an item on another site (the item stays,
  outside the group, and the group's count follows), adds a trigger that
  refuses a relationship not on its group's site or a grouped item not on
  it, whatever writes the row, and an index on `(tenant_id, target_id,
  group_id)` for memberships.
- Types: `GroupRules` holds every stored type with its owner and builds the
  set each site sees (the network's and its own) the first time the site
  asks; the main site, a single site and work outside a site see the
  network's alone. A write about a locked group reads the set of the group's
  own site, whatever the current scope. `save_type` stores the request's
  site (none on the main site or outside a request) and refuses a name
  the other side holds; a network type is checked against every site's
  types, since every site sees it (it may not hold any site's groups as its
  content); `delete_type` on a site deletes only its own. One rule
  (`group::rules::visible_to`) says which types a site sees, wherever the
  types are read.
- The one check: every group write locks the group with the request's site
  filter (`GroupService::lock_group_on_site`), so another site's group is
  `NotAGroup`, as a missing one is; an item put in a group must be on the
  group's site (`NoItem` otherwise, as a missing item); an item created into
  a group (`create_content_as`) must be on the group's site; and every
  relationship is stored with its group's site. Members are accounts of that site (a
  member named by id from another tenant is refused as a missing user), and the
  relationship is the group's site's.
- Reads: `stats`, `membership`, `individual_roles`, `groups_of_item`,
  `standing`, `members` and `groups_of_user` carry the request's site
  filter; `list_types` and `get_type` show the site's set.
- Caches: a grant entry on a site is keyed
  `group:grants:site:{site}:{user}:...`, and computed from the viewer's
  memberships of that site's groups only; a site type's epoch is
  `group:grants:epoch:site:{site}:type:{name}`. A network type's epoch and
  every key outside a site are the keys they always were, so a single
  site's cache is unchanged. The user epoch stays one per user: it is
  replaced by a membership change on any site, which retires that user's
  entries on every site, never fewer.
- Order: in Gather (both the page and the count query) and in every search
  statement the site filter now comes before the group predicate (the
  sitemap's already did). The site filter is the wall and group rules only
  narrow what it admits, so a query that fails closed on the site never
  depends on a group rule to hide another site's rows.
- The group tables join `tenant_scope::SITE_TAGGED_TABLES`, so a plugin's
  own SQL over them is refused on a site host. The `trovato_groups`
  directory lists the network's types only.

**Left for later.** Group roles still map from the network's roles, and
`bypass group access` is the network's, until site roles (BG4i). The
`trovato_groups` plugin's directory, content tab and counts read the group
tables with their own SQL, which this part refused on a site host. They work
on a site since: the content tab's statements over `group_relationship` are
scoped to the site by the plugin SQL scoping (BG54b), and the directory and
its counts read the kernel's `group-directory` call (BG118), which lists the
types the site sees and the groups of each the viewer may view, with counts
read once a type; plugin SQL over `group_stats`, which has no site column,
stays refused. The member pages, joining and group type administration go
through `group-api`. `tap_group_relationship` carries no site field; it
runs inside the request's scope. Outside a site scope in `host` mode (the CLI, a network
wide job) the item check and predicate see the network's types only.

## What part 8 built (BG4i)

Re-verified against `main` first (`b5356190` was the check of 2026-12-02;
`51629ba3` the recheck). The recheck differed from the plan in these places,
and the code was followed:

- `PermissionService`'s cache was already keyed by (site, user) since part
  4, so effective roles needed no new cache, only a second source on a site.
- `roles (name)` is the `ON CONFLICT` arbiter of every plugin migration that
  seeds a role (`trovato_comments`, `trovato_media`, `trovato_categories`,
  `trovato_redirects`, `trovato_oauth2`, `trovato_image_styles`, `goose`)
  and of the test fixture, so the planned "unique name per tenant" key would
  have broken them; the key stays and a site role's `name` is a storage key.
- `performance_test` pins the text of the three statements that load an
  authenticated user's roles, so assignments on a site went to a table of
  their own instead of a `tenant_id` on `user_roles`, which leaves those
  statements, and a single site, untouched.
- No permission gates a site's own settings yet (the settings screens ask for
  `administer site`, which is network only); the owner's allowlisted
  settings arrive with the admin screens (BG4j).

**What changed.** Migration `20261231000500` (expand only) adds
`roles.tenant_id`, `roles.local_name` and `user_tenant_role`, with the two
triggers above. `services::site_roles` seeds, adds roles, adds, lists and
removes members, and disables and enables a site; `trovato site member`,
`role`, `disable` and `enable` call it. `PermissionService` adds the site's
assignments to the network's on a site (one statement on a cold entry), and
keeps the network wide role names apart for the rate limit. The network's
role lookups (`Role::list`, `find_by_name`, `find_by_id`, update, delete, and
the config export and import) see network roles only, so a site's role never
becomes a config entity or appears on the network's role screens. The gate
is `middleware::tenant::refuse_on_disabled_site`, run first by the maintenance layer.

**Left for later.** The admin screen for disabling a site (BG4j); the ones for
members (BG138) and roles (BG145) are built. Adding a member by name is an operator or owner action with no
invitation, so the member list shows the account once it is added; an
invitation flow is out of scope. A network setting that names a role (a
tile's role list, the field access reference plugin's role rules) matches a
site role of the same name on that site; the rate limit and upload limits
read network roles only.

## What part 9 built (BG4l)

Re-verified against `main` first. The recheck differed from the plan in
these places, and the code was followed:

- `gather_query` already had `tenant_id` (part 5), but its key stays
  `query_id` alone, and its save let a site's host update a shared (network)
  gather and delete one. That is a site role editing a network definition, so
  the save and the delete now touch a shared gather from the main site or
  a job only. Two sites owning a gather of one `query_id` is not built (the
  registry, the routes built from it and the feed addresses key on the id);
  see "Left for later".
- `item_type (type)` and `text_format (format)` are the `ON CONFLICT`
  arbiters of the previous release, of every plugin registration and of
  several test fixtures, so, as with roles in part 8, the existing keys
  stay. A site's own definition is a row of a table of its own,
  `site_item_type` and `site_text_format`, keyed `(tenant_id, name)`, and the
  existing tables stay exactly the network's.
- `item.type` named `item_type(type)` as a foreign key, which a site's type
  cannot satisfy; it is replaced by triggers with the same meaning (an item's
  type is a network type or its own site's; a type that items use is not
  deleted).
- The kernel has no per type tables for field storage; fields live in the
  type's `settings` JSON, so they follow the type. `search_field_config` (read
  by the live search, in `item_search_vector`, and by the static index job)
  and `lens_config` (display lenses) were keyed by type name alone and were
  not widened here; S11 did it.

**What changed.** Migration `20261231001000` (expand only) creates
`site_item_type`, the shadowing triggers (a site's type never takes a network
name, a network type never takes a site's, under a lock per name), replaces
the `item.type` foreign key with triggers, and gives every existing site's
owner role `administer site item types`, `administer site gathers` and
`administer site text formats`. Migration `20261231001100` creates
`site_text_format`, whose `filter` the database limits to `escape` and `html`,
so no write of any kind stores an unfiltered site format, with the same
shadowing triggers.

- Models and registries resolve per request, from memory, through
  `tenant_scope::site_host_tenant`: `ContentTypeRegistry` holds a second cache
  keyed `(site, name)` beside the network's and answers the site's own type
  first, then the network's; the text format registry builds each site's set
  (network plus own) once when the formats load. Both are refilled by their
  writes, the existing generation bump and the periodic reload, so no query is
  added on the read path. On a site's host a write always goes to the site's
  own table, so a network type or format is never found there to edit.
- Permissions: `administer site item types`, `administer site gathers` and
  `administer site text formats`, held by every site's `owner` role and
  network only in no sense: they are site permissions. The admin screens
  require `administer site` (`administer text formats` for formats) on the main site and a single site, and the
  site permission on a site's host, where a definition that is not the
  site's own answers `404` as a missing one. `use <format>` for a format a
  site owns is the one `use ...` permission outside the network's list that a
  site role may hold, and only on that site.
- Single sites (`default` and `header` modes) and the main site see
  the network's tables alone; nothing changed for them.

**Left for later.** The same `query_id` on two sites; a record kind for item
types in the importer (an import into a site uses the site's own types, and
a site's own types are created at its admin screens or through its scope);
the static index job, which read the network's types only (search weights and
lenses are each site's own since S11); pathauto patterns and display settings keyed by type
name read the site's own `site_config`, which is already per site. A site's
own roles for a format are granted on the site's Permissions page (BG145) or
with `trovato site role add`.

## What part 10 built (BG4m)

Re-verified against `main` first (`b5356190` was the check of 2026-12-02;
`dedb3862` the recheck). Every fact held, with these differences, and the
code was followed:

- `plugin_status` (migration `20260219000001`) is network wide, as stated.
  Its readers are the ones named plus `routes/plugin_admin.rs` (the network's
  plugin screen); none of them changed.
- Taps, routes and contributions are built from the enabled set at startup,
  but the set itself (`AppState::enabled_plugins`) is a runtime set that the
  plugin gates, plugin served routes, owned vocabulary routes and the admin
  navigation already read per request. Filtering that set and the tap
  registry by the request's site reached nearly every place at once.
- Part 4 scoped plugin cache keys, variables and jobs, but no plugin owned
  table: only `redirect` (the plugin's own migration `004`, part 3) and the
  per user `external_identity` carried `tenant_id`. `book_page`,
  `item_translation`, `editing_lock` and `doc_ingest_status` hold one site's
  content without it; each plugin gains a migration adding it.
  `doc_ingest_mapping` and `config_translation` hold definitions and
  configuration, not site content, and stay network tables; see "Left for
  later".
- `plugin/db_policy.rs` is unchanged but for `plugin_site_policy` and
  `plugin_tenant` joining the protected tables.

**What changed.** Migration `20261231001300` (expand only) creates
`plugin_site_policy` and `plugin_tenant` and gives every existing site's
owner role `administer site plugins`. `plugin::site_plugins` holds the
snapshot, `active_here`, and the services: `set_policy` (`trovato plugin
policy`), `set_for_site` (`trovato site plugin enable|disable`, the
operator's, and the only way an `operator_assigned` plugin reaches a site),
`set_by_member` (a site role with `administer site plugins` on its own site,
`site_choice` only) and `offered_to` (what a site's roles see:
`site_choice` and `required`, never `network_only` or
`operator_assigned`). `plugin_tenant.set_by` keeps the operator's rows apart
from a site's, and only the operator's run an `operator_assigned` plugin.
`TapRegistry::get_handlers`, `has_tap` and `handler_count` (the last two
reading the site's plugins once and copying no handler),
`AppState::is_plugin_enabled` and `enabled_plugins`, the menu registry's
navigation and local tasks, `GatherService::serves`, the gather extension
registry's filters, relationships and sorts, field kinds, plugin static
files, `plugin-api` `invoke` and `plugin-exists`, and the audit trail ask
`active_here`. The plugin gates, `/api` plugin routes and plugin served
routes answer a plugin the site does not run with the site's not found page,
so it cannot be told from an absent route.

Plugins that declare one route shape (BG53): two plugins may declare one
method and path shape under different parameter names (`/group/:id`,
`/group/:slug`), which axum registers once and panicked on twice.
`routes::plugin_api::served_api_entries` groups them by shape and the router
registers one route per shape whose handler chooses per request
(`SharedRoute::choose`): the first of them, in registry order (plugin weight,
then name), that `AppState::is_plugin_enabled` (so `active_here`) admits.
On a site's own host that is the one the site runs; off one it is the first
enabled network wide. Each is handed the parameters under the names it
declared. A route of one plugin reads nothing new per request. Two of them
running on one site are served by the first and logged once per site and
shape; `site_plugins::enable_for_site`, which `trovato site plugin enable`
and the network screen's assign call, refuses that state before any write.
A plugin route the kernel answers (a `KernelProbe` of the kernel routes,
which runs no handler) or that axum refuses beside the gather, feed and
owned vocabulary routes is skipped and logged once, and listed by `trovato
plugin list`, so no plugin input can fail a router build. Four plugin migrations add
`tenant_id` with a trigger taking the item's site; the `editing_lock` one
finds the item by its primary key and skips the lookup when a renewal leaves
the locked entity alone.

**Left for later.** The site's plugin screen (with the admin screens,
BG4j), which calls `offered_to` and `set_by_member`. Scoping plugin storage in
the host is "Plugin storage per site" (BG54a, structured calls; BG54b, raw
SQL). `doc_ingest_mapping` per site item type and
`config_translation` per site configuration. A plugin's network wide
`tap_cron` still runs once, unscoped; a plugin that should do per site cron
work enqueues per site jobs. Plugin timers stay network wide (one per owner
and name, with no site), for the reason part 4 gives. The registries built
at startup (assistant scopes, page builder components, declared
permissions, plugin template directories) are not filtered per site, though
every tap behind them is. The config export and import carry no policy or
per site row. Dependencies between catalogue plugins are not checked per
site: enabling a plugin on a site does not enable what it depends on. A job
queued on a site before the site disabled its plugin fails as one for an
absent plugin and is dead lettered rather than kept. A plugin chosen for a
slot can be given a policy other than `required`. A site created by the
previous release during the rollout has an owner role without `administer
site plugins`. The edge cache purge on a change is network wide, since pages
carry no site tag. The snapshot is read again in full every minute on every
server.

## What part 11 built (BG4j)

Titled part 11 because it landed after parts 9 and 10. Re-verified against
`main` first: every service the screen needed existed except three, which
were added beside the others (removing a site's domain and making one
primary in `services::tenant_service`, and `site_plugins::sites_running`,
read from the snapshot), and `tenant_service::create_site` now names the
field a refusal is about, so the screen can show it beside that field.

**The admin screen.** `routes::admin_network`, at `/admin/network/sites`,
`/admin/network/sites/{site}` and `/admin/network/plugins`, for a holder of
`administer site` on the main site in `host` mode. On a site's host and
on a single site every route is the site's not found page, for everyone, so
the screen cannot be told from a path nothing serves; the dashboard links to
it on the main site only. A network administrator lists the sites,
creates one (machine name, display name, owner by exact username or email,
an optional custom domain), adds and removes a site's domains and makes one
primary, adds members by exact username or email with one or more of the
site's roles and removes them, disables and enables the site, assigns and
unassigns each catalogue plugin a site runs only when assigned, and sets
each catalogue plugin's policy, seeing the sites it runs on. Every change
goes through the services the CLI calls, so it applies at once on every
server. Every form is a kernel form, with its token checked, its errors
listed at the top and tied to their fields. The member form answers with
the same status, page and message for an account that exists and one that
does not, as `add_member` does, though the member list it returns to then
shows the account that was added: the screen is for `administer site`, which
may know the accounts, and does not set out to hide them. No
navigation entry was added: a sidebar entry shown in one mode only would
change the navigation every other test reads.

**Route coverage.** `tenant_isolation_test`'s
`every_route_has_an_isolation_row_or_is_network_wide` lists every route the
test app could register, as a method and a path, and fails, naming each,
for any route no row in the file reaches with that method and that is not
on its commented network wide list (the probes, the domain check endpoint,
the installer, metrics, the cron trigger and the mail webhook). The
kernel's routes are read from every `.route(` call in its source (the path a
string, a module constant or a `format!` of constants, the methods those
its method router chains) and from the account tables; a `.route(` whose
path the scan cannot read fails the test until it is listed with where its
routes come from instead: the API routes from `kernel_api()`, the admin
shell from `admin_nav`, plugin routes from the routed menu entries and owned
vocabularies of every plugin `ci-build-plugins.sh` builds, each loaded on a
runtime of its own whether this app enables it or not, gather routes and
feeds (with their arguments) from the gathers. It found 280 of 344 paths
with no row, then, keyed by method, 130 more routes (the form handlers
behind pages that had a `GET` row, and the routes of plugins the app does
not enable). Each now has one in `ROUTE_ROWS`: a read asked by the network
administrator on site A with site B's ids in the path, a write by A's own
owner, as its form posts it with the session's token (refused for every
network page and action). The kernel forms that act on B's comment or
category by id are also posted by the network administrator with the form
A renders for its own (token and build id), so only the site filter stands
between the handler and B: each answers `404`, B is unchanged, and the
same form approves A's own comment. None leaked; none was changed. On the way, two things site hosts did differently from a single
site were fixed: a site's pages showed the network's site name and slogan,
never the site's own (`SiteConfig::all_shown_here`, still one statement),
and an item type lookup on a site's host ran two statements where a single
site runs one (`ItemType::find_by_type`, now one).

**Measured.** On an Apple silicon Mac Studio, one
PostgreSQL 16 and one Redis 7 in containers, a site from `trovato generate
--items 20000` (20,000 posts, 20,000 comments, 1,000 members), release
builds of `main` (`28788bbb`) and the branch served from the same directory
against the same database, `scripts/bench.sh --pages "item feed" --runs 3`
(2,000 anonymous requests from 8 workers per run, each row the
aggregate of its three runs), in the order listed: one `main` round, three
branch rounds, one more `main` round:

| build | round | item median ms | item p99 ms | feed median ms | feed p99 ms |
|---|---|---|---|---|---|
| `main` | 1 | 9.93 | 12.23 | 17.62 | 27.47 |
| branch | 1 | 9.86 | 11.69 | 16.99 | 26.33 |
| branch | 2 | 9.92 | 11.55 | 17.04 | 25.98 |
| branch | 3 | 10.67 | 12.77 | 17.51 | 26.63 |
| `main` | 2 | 9.77 | 11.65 | 17.96 | 27.76 |

The branch's first two rounds match `main`'s (9.86 and 9.92 ms against 9.77
and 9.93 ms on the item page; the feed a little faster). Its third was 0.74
ms slower on the item page than `main`'s slower round, but 0.75 ms slower
than its own first two too: the branch's rounds spread 0.81 ms among
themselves, and no branch round differs from a `main` round by more than
0.90 ms. With two `main` rounds and three branch rounds this finds no
difference between the builds beyond the variation of one build, and cannot
rule out one smaller than about 0.9 ms on the item page. (Two earlier `main` rounds, served
from a separate checkout's `templates/` and `static/`, measured 11.1 and 20.1
ms; served from one directory the builds agree, so that gap was the
directory, not the code.)

In `host` mode, with 1,000 sites routed (`a_thousand_sites_cost_no_statement_per_request`,
which runs in CI): a warm anonymous item page runs 11 statements on a single
site, 11 on the first of the 1,000 sites and 11 on the last, each the same
statement but for the site's filter; a site's front page runs 9 to the single
site's 10 (no network gather fills it). Host mode adds no statement per
request and none per site. The benchmark beside it,
`measure_a_thousand_sites` (`cargo test --test tenant_isolation_test --
--ignored --nocapture`, minutes, run by hand), gave the hit rates under
"Cache invalidation per site" and the memory: the process grew 0.7 to 0.9
KiB a site for routing (the domain directory), and 14.6 to 24.5 KiB a site
once each site's one post had been read (cached item, its rendering and
permissions), over five runs. These are the test process's resident size:
the first sample is taken once the test's own lists of the sites exist,
but the server and the test share one process, so the figures are rough.

**Screenshots** (`docs/images/bg4/`), taken with headless Chromium and
`docs/tutorial/images/screenshot.mjs`, which now takes `--base` and a base
per shot, against a release build in `host` mode with `localhost` as the
main site's host and base domain and the theme demo sites (`trovato generate
--demo themes`) moved to `a.localhost`, `b.localhost` and `c.localhost`:
the site list, the create form refusing a bad machine name and an unknown
owner, a site's domains and members, each site's front page, a post and a
full page, the disable action and the disabled site's `503`. axe-core
found no serious or critical violation on any once two stock theme colors
were darkened to meet AA (comment dates and the comment sign in link) and the
disabled site's bare page gained a language and a title.
BG69 retook the four network screens and the disabled site's `503` against
four new sites (`harbour`, `kitchen`, `north` and a disabled `annex`) once
the screens said site; the front pages and posts were left as taken.

## What was built

One line per part, in the order they landed:

- BG4c, part 1: `host` resolution by the request's host name, the
  `tenant_domain` table and its service and CLI, per site settings, the
  main site's host and the certificate check endpoint.
- BG4d, part 2: items, revisions, comments, categories and gathers scoped
  by site, and the isolation suite.
- BG4e, part 3: aliases, redirects, files, menu links and tiles scoped by
  site.
- BG4f, part 4: in process and Redis caches, plugin cache keys and
  variables, queue and cron jobs scoped by site.
- BG4g, part 5: each site's own address, feeds, sitemap and canonical
  links, and the routers rebuilt while the server runs.
- BG4h, part 6: search and its tables scoped by site.
- BG4k, part 7: groups per site.
- BG4i, part 8: site roles, membership, group roles mapped to them, and
  disabling a site.
- BG4l, part 9: per site item types, gather definitions and text formats.
- BG4m, part 10: per site plugin enabling and the catalogue policies.
- BG4j, part 11: the network administrator's admin screen, the route
  coverage test, the screenshots and the benchmark.

What remains, as backlog:

- Site owners adding their own custom domains, with DNS proof of control.
- Plugin code uploaded by a site (today the operator installs every
  plugin; a site only enables what the catalogue offers it).
- Per tenant cache generations: the benchmark above shows a write on any
  site empties every site's cached entries of its kind, so on a busy
  network the cache holds less than it would for any one site alone.
- The site's own plugin screen, which calls `offered_to` and
  `set_by_member` (part 10 built the services; nothing renders them yet),
  and a navigation entry for the network screens.
- Everything each part lists under its own "Left for later".

## What BG43a built: config import and export into one site

Re-verified against `main` (`25a06850`) first. The facts the plan named
held, with these differences, and the code was followed:

- BG4l left item types and text formats writing to `site_item_type` and
  `site_text_format` whenever a write runs in a site's scope, and categories,
  tags, aliases and files already took `tenant_scope::write_tenant()`. The
  config storage's own SQL for items, tiles, menu links, tags and gathers
  named no site, so those rows took the column default (the network's).
- The content importer's `--site` (B458) built its scope in `main.rs`; that
  lookup is now `tenant_scope::of_site`, shared by `trovato import` and
  `trovato config`.

**What changed.** `trovato config import <dir> --site <machine_name>` and
`trovato config export <dir> --site <machine_name>` run the whole command in
the site's scope (`network_host: false`), and the config storage reads and
writes the scope's tenant. Without `--site` nothing changed.

| Config entity type | Class | Read and written by |
|---|---|---|
| `plugin_status` | network only (a site's plugins: `trovato site plugin enable`) | `plugin_config::save_status` |
| `variable` | per site for a site's own settings (`config_storage::site::variable_not_per_site`; widened by BG52a, below), else network only | `direct.rs` variable helpers, `SiteConfig::set_for_tenant` |
| `language` | network only | `Language::upsert` |
| `text_format` | per site (`site_text_format`) | `content::text_format::save` |
| `role` | network only (a site's own roles: `trovato site role add`) | `direct.rs` `save_role` |
| `item_type` | per site (`site_item_type`), fields in its settings | `ItemType::upsert` |
| `lens` | per site (`site_lens_config`, S11) | `display::store::save` |
| `vote_kind` | network only | `votes::kinds::save` |
| `category`, `tag` | per site | `Category::create`/`update`, `direct.rs` `save_tag` |
| `search_field_config` | per site (`site_search_field_config`, S11) | `search::weights::configure` |
| `gather_query` | per site (`tenant_id`; `NULL` is shared) | `direct.rs` `save_gather_query` |
| `stage` | one site's; Live is every site's, and a site takes only its default mark | `direct.rs` `save_stage`, `save_site_stage` |
| `url_alias` | per site | `direct.rs` `save_url_alias` |
| `file` | per site, bytes under the site's prefix | `FileService::store_within_ceiling` |
| `item` | per site | `direct.rs` `save_item` |
| `item_translation` | per site, its item's (an item beside it) | `direct.rs` `save_item_translation` |
| `tile`, `menu_link` | per site | `direct.rs` |
| a plugin config table | per site when it has `tenant_id` (`redirect`), else network only | `plugin_config::save_row` |

The class is decided once, in `config_storage::site`. Under `--site`:

- **Skipped.** A file of a network only type, a variable that is not a
  site's own setting, and a row of a plugin table without `tenant_id` are
  skipped before validation, each with one warning naming the file and the
  reason, counted as `skipped`; nothing is written for them anywhere. `env:`
  values are never resolved for a site (the secret variables are network
  only).
- **Inherited.** A file whose id the network holds, stored exactly as the
  file says (a built in text format, a gather a plugin
  seeded), is what every site inherits already: skipped with a warning and
  counted as `skipped`. So a whole single site export loads into a hosted site,
  writing only what is the site's own.
- **Refused.** Any other file whose id or key is stored on another site or
  on the network (for item types and formats, which are keyed per site,
  only a network row of the name counts), a menu link whose parent is not
  the site's, and a tile whose machine name (unique across every site)
  another site or the network holds, fail validation, so the import writes
  nothing, exits nonzero and names every such file: the rule the content
  importer's `refuse_other_site` applies. A text format's site rules (never
  unfiltered) are checked after this narrowing.
- **Unchanged.** An entity stored exactly as its file says is not written
  and is counted as `unchanged`, so importing a site's own export reports
  no change.
- Validation reads a site's own item types too, so an item of one is
  checked against its fields.
- **Export** lists each type and keeps the rows stored on the site: a
  network type, format or gather the site only inherits is not exported,
  nor is a network only type, nor a variable that is not a site's own
  setting (warned).
- The cache bump and the search index rebuild after an import stay whole:
  the cache generations and the static index are network wide.

`--site` naming the main site, or no site, is refused before
anything is written, schema preparation included. An import into a site
runs no plugin migrations (a server's boot runs them for the network),
resolves no `env:` value, and knows a plugin row by the key in its body,
the one it is written under, whatever the file is named. The storage's own
upserts of items, tiles, menu links and gathers update nothing another
site or the network holds under `--site`, which holds against two imports
running at once, not only the import's own check. A network only file is
skipped unread, so a malformed one stops nothing.

**Left for later.** A plugin enabled for a site only (not on the network)
has its config table read by an export only when the network enables it.

## What BG43b built: one config directory into several sites

Re-verified against `main` (`d8310ca7`) first. BG43a was on `main` and
remapped nothing: every id another site held was refused. Items, aliases,
menu links, tiles, files and tags have globally unique UUID keys (`item.id`
is global, part 4), so two sites cannot hold one directory's ids. The
references to those ids are not columns of their own: an alias source and a
menu link path are `/item/<uuid>`, the front page is the same text in a
variable, and item fields, tile and gather settings and plugin rows hold
ids as JSON strings.

**The rule.** Under `--site`, `remap_ids` (`config_storage/yaml.rs`) runs
once, after the files are read and before they are checked against what the
sites hold. For each of `item`, `url_alias`, `file`, `menu_link`, `tag` and
`tile` it asks `site::holders` which ids of the set another site holds. Those,
and the ids the site already holds a copy of (the other site may have
dropped the original since), get a new id: a UUIDv5 of the target site's id
and the old id, so a rerun gives the same copy. An id that is free or already the site's
keeps its id, so a site's own export imports back unchanged and the first
import of a directory keeps the source's ids. An id the network holds is
decided as in BG43a (inherited, or refused). A translation is keyed by its
item's id and follows it. Item types and text formats are keyed by a name that is
already per site, so they are never remapped.

**The reference kinds**, each rewritten by `rewrite_ids` from the one table:

| Where | How it is written |
|---|---|
| the entity's own id | `id`, `item_id` of a translation |
| alias source, menu link path | `/item/<uuid>` text |
| menu link parent, tag parents | `parent_id`, `parents` |
| `site_front_page` and any variable | a string value |
| item and translation fields (item, file and tag references, links, bodies) | any string value, whole or inside a path or HTML |
| tile `config` and `visibility` | any string value |
| gather `definition` and `display` | any string value |
| plugin config rows | any string value |

A UUID anywhere inside a string, in its hyphenated or 32 digit form, is
replaced when the table has it, wherever the string is (a URL or quoted text
included). An object
key that names a remapped id is refused with the file named and nothing
written, as is a gather that no longer parses after the rewrite. A `/item/<id>` path (an alias source, a menu link path, a variable) that names
an item another site holds and the set does not carry is refused with the file
named and nothing written. Other references to an id outside the set (a
field value) are left as written: the import cannot know which copy was
meant.

**Reported.** The summary and `--dry-run` print `remapped <type> ids: <n>`
for each type, even when the rerun then changes nothing.

**Not remapped.** A gather's `query_id`, the machine names of a tile and a
category and a tag's `slug` are names, not ids. Each is the site's own (since S7
and S8), so a directory that holds them loads into every site. A plugin table row with a UUID key (a redirect) is not remapped and
still stops the second import. The content importer (`trovato
import`) is unchanged and keeps refusing another site's ids
(`refuse_other_site`); the extractor already namespaces its ids with
`--site-key`.

## What BG52a built: a site's own name, slogan, front page and plugin settings

Re-verified against `main` (`e046af7e`) first. `variable_not_per_site`
refused every key `SiteConfig::site_role_may_write` did not allow (the theme
choice and theme settings), so `config import --site` skipped a site's
name, slogan, front page and every plugin variable; `SiteConfig::site_name`
read the default tenant's row; and the front page path was one cached value
for the whole install, so every site's `/` tried the network's front page
first (the BG44 note in `docs/deployment/hosted-tenancy.md`, superseded
here).

**What a site's config holds.** A site holds its own row of:

- `site_name`, `site_slogan`, `site_front_page`, `llms_txt` (BG92) and
  `site_mail` (BG146) (`models::site_config::SITE_CONFIG_KEYS`);
- the theme choice and theme settings (what a site role may write,
  `SiteConfig::site_role_may_write`, unchanged);
- every `plugin.<plugin>.<key>` variable of a plugin the site runs: enabled
  on the network (`plugin_status`) and running on the site under its site
  policy (`plugin::site_plugins::active_on`, read fresh for the command). A
  variable of any other plugin is skipped with a warning naming the plugin.

Every other variable stays the network's and is skipped with the existing
warning, and so does a plugin's secret (`SECRET_VARIABLE_KEYS`), even of a
plugin the site runs: a config set carries a secret only as an `env:`
reference, never resolved for a site, and the import's secret check reads
the network's row. `SITE_CONFIG_KEYS` is an import and export rule, not a write right:
what a site role writes from the theme screens is still the theme keys
alone, and these keys have their own permission and screen ("What BG146
built" below). An export writes the same set, so it
imports back with nothing changed.

**Name and slogan.** Pages already showed a site's own name and slogan
(`SiteConfig::all_shown_here`, part 11). Every other reader of the name now
goes through `SiteConfig::site_name_here` (and `site_slogan_here`): the
maintenance page, the admin banner, mail built by a request (password
reset, registration, email change, account deletion, an account created by
an administrator, comment notices, account recovery, a plugin's mail
footer), AI search expansion, sentiment classification, the chat
assistant's prompt and the user data export. On a site's own host, or in a
job of a site, the site's own row when it has one, else the network's;
everywhere else exactly the statement `SiteConfig::site_name` runs, so a
single site and the main site cost what they did. `SiteConfig::site_name`
and `site_slogan` stay the network's own, for the network's settings form
and boot.

**Mail.** A message queued with no site named (`NewMail`) is queued for the
site of the current scope (`tenant_scope::write_tenant`), not the network,
so the mail worker's sender (`From` name) is the site's own name. A route
that queues its mail from a spawned task carries the request's scope into
it.

**Front page per site.** `with_front_page` still wraps the whole
application, outside `resolve_tenant`, because the rewrite must happen
before routing. It asks the tenant middleware's own resolver
(`middleware::tenant::site_of_host`, the `TenantDirectory` lookup
`resolve_tenant` makes, no second table) which site the `Host` names. On a
site's own host the path is the site's own `site_front_page`, read with
`SiteConfig::get_own_for_tenant`; with none, the site's `/` is the stock
front page, its own promoted items, and never the main site's front page. The
main site, a single site and `header` mode read the network's value as
before. `FrontPageConfig` caches the path per site (`None` is the network)
in a bounded `moka` cache (the per site capacity rule of the content type
registry, `MAX_SITE_CAPACITY`), cleared whole by the `SiteConfig`
generation bump, with the same one minute bound on staleness; a warm hit
costs no statement. A read that started before a clear is not cached, so
a value read before a write never outlives the write's clear; a broken
front page is logged once per site and path. Moving the rewrite inside the tenant layer was rejected
as the larger change: axum picks the route before any layer runs.


## What BG39 built: account and group mail links name their site

Re-verified against `main` first. `routes/auth.rs`, `routes/password_reset.rs`
and `routes/admin_user.rs` already read the site's address from
`AppState::base_url`, which returns the site's primary domain from the
in-memory directory (never the requesting host), so the owner's own domain is
used whenever it is primary. What still named `SITE_URL` were the group
invitation links, the plugin mail unsubscribe link and footer, and, more
subtly, every link in mail that waits in the outbox: it was written at queue
time, so a domain made primary meanwhile was not the one it carried.

**What changed.** `EmailService` holds the domain directory
(`set_domains`) and builds a link's start with `link_base`: inside a site's
scope it is `SITE_URL_MARKER`, and everywhere else (single site, network
host, no scope) exactly `SITE_URL` without
a trailing slash, so a single site's queued rows and sent mail are byte for
byte what they were. The `MailWorker` replaces the marker, in the text body,
the HTML body and the `List-Unsubscribe` URL, with the primary domain of the
row's `tenant_id` read from the directory at the moment of sending, as it
mints a one time secret at that moment. The tenant already rides on the
outbox row (`mail_outbox.tenant_id`, from `write_tenant()` at queue time, so a
job queued under `tenant_scope::for_job` carries its site); no payload field
was added. `AppState::mail_base_url` is `link_base` for the account mail
routes. The mail log shows the marker as `[the site's address]`. The
site name was already per site (`SiteConfig::site_name_here`, request or
job). The CLI, which has no scope, mails `SITE_URL` as before (`trovato user reset-password` sends no mail). A site the directory does not know at queue time still gets its marker, and the worker falls back to `SITE_URL` if it is still unknown at send. The worker replaces the marker only in a site's mail, so a single site's mail is never rewritten.

**Form action origin.** `content/filter.rs` `set_site_origin` stays network
wide. The `full_html` filter is a pure function over a text, run from
templates, saves and jobs alike, with a process wide `OnceLock` origin and no
handle on the directory; giving it one would make every filter call read the
current site from a task local it may not run under. The cost of leaving it
is on the safe side: on a site, an absolute form action to the site's own
address is dropped like any other absolute action, where a path (what the
editor should write) is kept.

**Inventory of `site_url`, `SITE_URL` and `site_name` in outgoing mail.**

| Use | Scope after BG39 |
|---|---|
| Verification link and "new registration" notice (`routes/auth.rs` `do_register`) | per site, resolved at send |
| Email change confirmation (`routes/auth.rs` `profile_update`) | per site, resolved at send |
| Password reset (`routes/password_reset.rs`) | per site, resolved at send |
| Administrator created account mail (`routes/admin_user.rs`) | per site, resolved at send |
| Account deletion notice (`routes/user_delete.rs`) | names the site (`site_name_here`), carries no link |
| Plugin mail to a user: footer and unsubscribe URL (`host/mail.rs`) | per site, resolved at send |
| Plugin mail to an address: footer (`host/mail.rs`) | per site, resolved at send |
| Group join request, approval and invitation links (`group/flows.rs`) | per site, resolved at send |
| Comment notice item link (`routes/comment.rs`) | per site, resolved at send |
| Data export notice (`services/data_export.rs`) | per site, resolved at send |
| `From` name and `Reply-To` (`services/mail_worker.rs` `sender`) | per site (BG52a) |
| WebAuthn relying party (`state.rs` `build_webauthn`) | network wide: passkeys, out of scope |
| Form action origin kept by `full_html` | network wide, see above |

## What BG146 built: site owners change their site's settings

**The problem.** A site's name, slogan, front page and `llms.txt` text were
the site's own in storage and on every page (BG52a, BG92), and its mail
worker read a site's own `site_mail`, but only `config import --site` wrote
the first four and nothing wrote the last. `/admin/config/site` is the
install's, not found on a site's own host, and takes `administer site`, which
no site role may hold.

**What changed.**

- **One permission**, `administer site settings`, in every site's seeded
  `owner` role and given to the owner role of the sites that existed by a
  migration (`site_owner_settings`). `SITE_ROLE_KEYS` is not wider: it says
  what the theme screens' writers may set, and this permission alone decides
  who writes these five keys.
- **One service**, `services::site_settings`. `save` takes the site's id,
  checks every value, and in one transaction writes only the rows that change
  and one `site.settings_changed` event holding the names of the changed keys,
  never the values. Its checks are the network form's too. A value equal to
  the inherited one is not stored, and a cleared email address, front page or
  `llms.txt` text removes the row, so the network's address is back or there
  is none.
- **One screen address, two pages.** On a site's own host
  `/admin/config/site` answers `routes::admin_site_settings`, a form of its
  own rather than the network's with parts hidden: a posted field it does not
  have is not read. It saves through the tool `site_settings_save`, sending
  only the fields that differ from what the form was drawn with, so an
  inherited value left alone is not stored even when the network's changed
  while the form was open. `/admin/config/site/test-email` and
  `/admin/config/site/maintenance` are still not found there.
- **Two tools**, `site_settings_get` and `site_settings_save`. They act on the
  site of the request's host and have no input that names one; on the main
  site and on a single site they answer a conflict.
- **The front page check asks the right site.** The check sends the path
  through the whole application, and a request with no `Host` is an unknown
  host in `host` mode. It now carries the site's own address, or
  `NETWORK_HOST` for the main site's form.
- **At once, on every server.** After the commit the front page paths, the
  gather settings, the view counter and the mail workers' `From` name and
  `Reply-To` are dropped here, and on the other servers by the `SiteConfig`
  generation bump; the edge cache is purged. A mail worker otherwise kept a
  site's old address for up to a minute.

**What stays the network's.** Registration, SMTP and the From address, the
session cookie, maintenance mode, the update check, audit handling, items per
page, view counting and `robots.txt`.

## What BG151 built: site owners manage their site's tiles

The rows were ready: `Tile` reads and writes the current site's alone, and a
theme places its default tiles on each site. Only `administer site`, which no
site role may hold, opened the screens. Now:

- **One permission**, `administer site tiles`, in every site's seeded `owner`
  role; the migration `site_owner_tiles` gives it to the owner role of every
  site there was. It is not a counterpart of `administer site`
  (`models::role::SITE_COUNTERPARTS`), which would open every other screen
  that asks for that.
- **One set of screens and tools**, with the permission chosen by the host
  (`services::tile_edit::permission_here`, `Tool::on_a_site`). None takes a
  site, and a tile of elsewhere answers as an id that does not exist.
- **One check**, `services::tile_edit`, under the form and the tools
  (`tile_list`, `tile_get`, `tile_create`, `tile_update`, `tile_delete`). A
  change names only what it changes, is laid over the stored config and
  visibility, and is written only if those are still what was read. A value
  equal to the stored one is never refused.
- **Stricter on a site.** There a text format must be one the person may use,
  and a gather, menu or content type one the site has; a refusal does not say
  whether another site has it. The network's administrator may still name one
  that does not exist yet. A tile in a format its editor may not use keeps its
  body, format and type.
- **One name, one tile.** A site's placements have unique names (BG15 part 15;
  the table `tile` had no such index). An add still looks for the name and
  inserts under the lock default tiles are placed under
  (`theme::default_tiles::lock_names`), so that it can say so.

## What BG79 built: every site has its own main menu

A hosted site without a `main` menu drew the network's plugin root entries as
its navigation, whatever the operator had enabled, and its owner could not
change that: only `administer site` opened the menu screens. Now:

- **A menu is its links.** There was no menu row then: a site had a `main` menu when
  it had a link in a menu of that name. (A menu is a record since BG100, and a link
  an item since BG15u: [menus.md](menus.md).) `seed_site_main_menu(site)`, a
  database function, gives a site without one Home, the posts' page where the
  site runs `trovato_blog`, and a `menu` tile in the `navigation` region.
  Site creation calls it in its transaction, the migration `site_main_menu`
  called it for every site there was, and `services::site_menu` calls it once
  for the main site, recorded as `main_menu_seeded`. The migration cannot do
  the last: a main site and a single site both have the default tenant.
- **Drawn once.** The site remembers the tile in `theme_tiles_placed`, read
  with the page's settings in the same statement. A page of a site that was
  given it tells the header of no main menu, so every theme's template draws
  none, and `menus_by_name` still has it for the tile and the sticky bar. A
  site with a menu of its own from before was given no tile, and its header
  draws it.
- **No plugin entries.** In `host` mode `menus` and `menus_tree` are empty. A
  single site, which has no such menu unless somebody makes one, keeps them.
- **One permission**, `administer site menus`, seeded and granted as
  `administer site tiles` was. On a site's own host a menu the site does not
  have answers as nothing there, and so does a link of anywhere else.
- **The seed yields.** Its links have ids made from the site and the path, so
  an import that brings `main` links takes away exactly those
  (`services::site_menu::Replacement`).
- **Deleting a site.** `site_config` rows cascade from `tenant`, as the other per site
  tables do, since every site has some now. Menu links and tiles did too; they are items
  since, and a site's items do not cascade.

**What BG100 changed of this.** A menu is a record ([menus.md](menus.md)). The
seeded tile shows the menu as a navigation bar (`display: main_nav`). Whether a
tile or the template draws `main`, `footer` and the account links is one
decision, `services::standard_menus::settle`, which took over the rule in
"Drawn once"; under a theme that draws its own menus the main menu of a hosted
site is still its tile's. Site creation also gives a site the tiles of the
other five standard menus.

## What BG85h built: a site's own static files

trovato.rs's content links to `/static/art/*.svg`, screenshots and raw markdown,
which its standalone install serves from `STATIC_DIR`. On a network that tree is
every site's, so those addresses answered 404.

**What changed.** `site_static_file` maps (site, path) to an object in the file
store, `local://{site}/site-static/{uuid}`, with its SHA-256 and size.
`trovato site static import` makes the rows match a directory. `serve_static`
looks in `STATIC_DIR` first and asks the table only on a miss, for the tenant of
the request's scope, so a request the install answers runs no statement and a
site can never replace a kernel script or stylesheet. Each stored version has a
URI of its own, so a tag never names another version's bytes. The caching headers
come from the row, so a 304 reads no object.

**Erasing and moving.** The rows cascade from `tenant`, and a trigger queues a
removed row's object in `pending_file_erasure` in the same transaction, so
deleting a site needs no step of its own for them; cron removes the objects. The
table is in the Inventory with the export key `file_managed` has (`tenant_id`
and the URI's prefix), which is what the export of the parts to come reads. An
import reserves its new objects in the same queue, a day ahead, and releases them
as it stores the rows, so one that stops half way leaves nothing behind.

**Safety.** Accepted types hold nothing a page runs. An SVG is sent with
`default-src 'none'` and `sandbox`, always enforced. The `/files/` routes refuse
the objects' keys, since they have no `file_managed` row and would otherwise
answer on every host as unmanaged files (V22), and no plugin may reach the table.

**Where this differs from the text above.** "A site's own look" puts a child
theme's assets under `{site}/theme/static/` and checks files "like any upload".
These files belong to content, not to a look, so they have a directory and a
table of their own; and the upload list refuses SVG and markdown on purpose, so
they have a list of their own, open to the operator's command only. S18 and S19
are unchanged.

## What S26 built: each site's own audit trail

`audit_log` and `tool_invocation` recorded what was done on every site and did
not say on which, so a site's owner could be shown neither.

**A row names its site.** Both tables have a `tenant_id`, and every writer
stores the site of the request or job, the main site outside one. What the
network's own screens and the command line do to a site is written to that
site's trail (`AuditTrail::record_on`): its domains, its members, its plugins,
its state, its roles, and an account's password, lock and second factor.

**The column may be empty.** The release before goes on writing during a deploy
and names no site. Such a row is the operator's and nobody else's, never the
main site's own: every reader on a site asks for `tenant_id` equal to the site,
which an empty one is not. The column has no default, so the plugin table helper
(`plugin/site_tables.rs`), which gives a table without the column one that
defaults to the main site, finds it there and leaves it, and
`trovato plugin site-tables --assign` refuses the audit log.

**A network administrator's row names nobody.** An account of the main site acts
as the network on every other, and so do the network's own screens and the command
line. (An account that is gone does too, for nobody can vouch for it. One of a third
site is a visitor, and is recorded as nobody.) Such a row on a site is stored with
`by_network`, no account and no address. The person is taken out when the row is
written and not when it is read, because the rows have many readers (the report, its
filter, sort and count, gathers, the API, a data export, a plugin's own SQL) and one
that forgot would tell.

**What else goes is never decided by comparing text with the person's name.** A
value left out because it was the name would answer whether a guess is the name. So:

| Row | What the site's row keeps |
|---|---|
| `audit_log`, from the network's screens or the command line | all of it: the kernel makes its details, and puts no person in |
| any other of `audit_log` | all but what is under a key that holds an account's name, address or IP (`name` of an account, `mail`, `username`, `ip_address` and so on, `PERSON_KEYS` in `services/audit.rs`), at any depth |
| `tool_invocation` | ids, numbers and booleans under the names the tool's schema gives them; every other text reads `[redacted]`. No credential, OAuth client or proposal id, and not the name of a tool that does not exist |

The acting account's own id goes from all of them: an id cannot be guessed. A write
service that adds a person's name, address or IP to a row puts it under one of those
keys.

**Who it was, and the whole of the row,** is in `audit_network_actor`, written by the
same statement. The operator reads it in the two reports, in a gather over
`audit_log` on the network host (`gather/query_builder.rs` reads the two tables as
one there), and in their own data export, where the kernel and not the plugin adds
the rows. No plugin may read the table, and a site's host never joins it.

**The reports.** `/admin/reports/audit` and `/admin/reports/tools` are on every
host. A site's own shows its rows for `view site audit trail`, which every site's
`owner` role holds and any role of the site may. The network host keeps
`view audit log` and `administer site`, shows every row, and has a Site column
and a filter by site, the rows of no site included. A single site's reports are
as they were. The Tool filter on a site offers the kernel's tools, those of the
plugins the site runs that the viewer may use, and what the site's own rows name; a
name it does not offer is answered with no rows, whether or not another site has it. A page in the later half is read from the far end, so the last
page costs what the first one does.

**Older rows.** The cron task `audit_rows_placed` reads both tables from the
oldest row, a thousand at a time, and gives a row its site when that is certain:
the site of the item or comment it is about, or else of the account that acted. The
account says so only for a row written after the migration that gave every account
a site of its own (`20261231002300_user_tenant`, by its time in `_sqlx_migrations`)
and not before that site was made: one account wrote on every site until then. Where
item and account differ, where neither says, where the account is gone, and where
an erasure took it out of the row, the row stays the operator's. A tool call that failed does not place its row by the item it asked
for. `audit_placing` keeps the place reached.

**Nobody changes a trail from a site.** There is no screen for it, and on a site's
own host a plugin's write to `audit_log` is refused, raw or structured. Retention
is the operator's setting for all sites, and a site's rows go with the site by
foreign key.

**The erasure ledger** records the site of each erased account. A replay takes
entries with a site and without one.

**Plugin migrations.** The columns of `audit_log` are added by the kernel's
migration where the table is there, and by the plugin's too, so a server runs with a
plugins directory of the release before. `audit_log` is a plugin's table with many
rows, and an index on it may not block writes. A plugin's migration file whose first line is
`-- no-transaction` now runs outside a transaction, as the kernel's do.

Such a build waits for every older snapshot in the database, and a session blocked in
`pg_advisory_lock` holds one. So whoever waits for a lock that is held while a plugin's
migrations run asks with `pg_try_advisory_lock` and sleeps between two asks: the
migration lock (`migrate.rs`) and the lock of a plugin's enable, disable and uninstall
(`plugin/lifecycle.rs`, `db::wait_for_advisory_lock`). An import of a site's static
files waits the same way, since the one before it may take minutes. The other advisory
locks are of one transaction, whose holder waits for no migration: a build may wait
for them, and ends.
