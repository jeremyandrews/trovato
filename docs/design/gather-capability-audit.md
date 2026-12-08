# Gather capability audit: the ordinary listings a content site needs

B337. This document answers one question against `main`, with a real
database, not a reading of the code: can a site builder make the ordinary
listings every content site has — latest posts, a tag or category page, an
author's posts, a year archive, related items, a table of contents, a teaser
list with images, and the supporting mechanics (pagination, sorting,
filtering, language, access, counts, feeds) — with Gather alone, and nothing
hand-built?

The proof is `crates/kernel/tests/gather_capability_audit_test.rs` (new rows)
plus the existing suite (cited per row below). Every claim in the table
either names the test that proves it or the file and line of the code that
causes it.

## Starting point

The Trovato website's templates used to link `/item/{{ row.id }}` with a
comment saying Gather rows cannot reach `url_alias`. That stopped being true
with `resolve_row_urls` (`gather_service.rs:1539`): every Item gather's rows
have carried a `url` — the alias when one exists, `/item/{id}` otherwise —
for some time, and the shipped templates (`templates/gather/row.html`,
`templates/gather/query--blog_listing.html`,
`templates/elements/tile--gather_query.html`) already read it. The stale
workaround survives only in the tutorial's own templates
(`docs/tutorial/templates/gather/query--ritrovo.open_cfps.html`,
`docs/tutorial/templates/elements/item--speaker.html`,
`docs/tutorial/templates/elements/item--conference.html`), which hard-code
`/item/{{ row.id }}` in seven places with no mention of `row.url` anywhere in
those files. The last pull request of this series (§5) fixes them, so the
material a new site builder is most likely to copy does not teach the
anti-pattern `resolve_row_urls` exists to eliminate.

Meanwhile two real gaps do exist, matching the two symptoms named in the
problem statement (B331): `/gather/core.url_aliases` and
`/gather/comment_admin_list` answer 500 ("base table is not a content
table"). §3 traces this precisely; it is the first fix in this series.

## Method

For each row: can it be done with a stored query definition (the JSON a
migration, a config import, or the admin builder writes) and a template, with
no custom Rust and no hand-built link? Four verdicts:

- **works** — done today, with a shipped, working example.
- **works but undocumented** — the kernel already does it, proven here
  against a real database, but no shipped example or doc teaches it, so a
  site builder has to read `gather_service.rs`/`types.rs` to find it.
- **missing** — no reasonable JSON-and-template path exists today.
- **broken** — a reasonable path exists in the type system but the kernel
  refuses or mis-executes it.

## 1. The checklist

| # | Row | Verdict | Evidence |
|---|-----|---------|----------|
| 1 | Latest posts | works | `plugins/trovato_blog/migrations/001_seed_gather_query.sql:5-53` (`blog_listing`: `item_type: "blog"`, `status equals 1`, `created desc`, a pager) |
| 2 | A tag or category page | works but undocumented | `crates/kernel/tests/listing_settings_test.rs::a_term_page_is_titled_by_its_term`, `::the_blog_tag_page_is_headed_by_its_tag` |
| 3 | An author's posts | works but undocumented | `gather_capability_audit_test.rs::author_route_param_resolves_an_account_name_to_their_posts` |
| 4 | A year archive | missing | `gather_capability_audit_test.rs::a_literal_epoch_range_filters_created_but_a_bare_year_does_not` |
| 5 | Related items | works but undocumented | `crates/kernel/tests/gather_current_item_test.rs::current_item_field_has_any_tag_finds_items_sharing_a_tag` |
| 6 | A table of contents | works but undocumented | `gather_capability_audit_test.rs::a_plural_include_lists_a_table_of_contents_in_weight_order` |
| 7 | A teaser list with images | works (Part 3) | `crates/kernel/tests/gather_row_files_test.rs` (whole file); `docs/design/Design-Render-Theme.md`, "Gather Rows Carry Their Files" |
| 8 | Pagination with a total | works | `gather_capability_audit_test.rs::pagination_reports_the_true_total_across_every_page` |
| 9 | Sort by a field or by date | works | `crates/kernel/tests/gather_sort_test.rs` (`a_numeric_field_sorts_numerically`, etc.) |
| 10 | Filter by a field value | works | pervasive; e.g. `blog_listing`'s `status equals 1`, every test file in this suite |
| 11 | A category or tag and its descendants | works but undocumented | `crates/kernel/tests/category_reference_test.rs::gather_finds_an_item_by_an_ancestor_tag` |
| 12 | The current item's own tags (contextual filter) | works but undocumented | `gather_current_item_test.rs::current_item_field_has_any_tag_finds_items_sharing_a_tag` |
| 13 | Published only and stage aware | works | `crates/kernel/tests/gather_access_test.rs::gather_hides_unpublished_shows_published_to_anon` |
| 14 | Language aware with fallback | works | `crates/kernel/tests/gather_translation_overlay_test.rs::a_gather_row_shows_the_translations_fields_and_falls_back_for_the_rest` |
| 15 | The row's pretty URL | works | `crates/kernel/tests/gather_row_url_test.rs` (whole file); already reaches the shipped templates |
| 16 | The author's display name | works | `crates/kernel/tests/gather_row_author_test.rs` (whole file) |
| 17 | An image field's file URL and alt text | works (Part 3) | `gather_row_files_test.rs::a_rows_file_field_carries_its_url_and_alt_text` |
| 18 | A referenced item's title and URL | works but undocumented | `gather_capability_audit_test.rs::a_plural_include_lists_a_table_of_contents_in_weight_order` (each included row carries its own `title`/`url`); also `gather_row_author_test.rs::a_gathers_own_author_include_is_not_replaced` |
| 19 | A count (comments, items per tag) | missing (tracked, BL-30) | `crates/kernel/tests/gather_language_test.rs::summaries_are_refused_on_content`; `docs/BACKLOG.md:129` |
| 20 | A date group (by year or month) | missing | same root cause as row 4: no date-bucketing operator, and grouping is refused on content (row 19) |
| 21 | Random or featured first | partly works, partly missing | `gather_capability_audit_test.rs::featured_first_works_via_sticky_then_created_random_order_has_no_variant` |
| 22 | An exposed filter or sort a visitor can change | filter works, sort missing; admin UI for filters is broken | filter: pervasive (row 10) + `listing_settings_test.rs`; sort: `gather_capability_audit_test.rs::an_exposed_sort_has_nowhere_to_live_on_quersort`; admin UI: §4 below |
| 23 | An RSS feed | works | `crates/kernel/tests/feed_test.rs` (whole file) |
| 24 | An empty state | works | `gather_capability_audit_test.rs::the_shipped_tile_template_prints_the_configured_empty_text` |

**Counts, by row, of the 24: 10 works outright (1, 8, 9, 10, 13, 14, 15, 16,
23, 24); 7 works but undocumented (2, 3, 5, 6, 11, 12, 18); 5 missing (4, 7,
17, 19, 20 — note 4 and 20 share one root cause, so that is 4 distinct gaps,
not 5); 2 partly both (21: featured-first works, random is missing; 22: an
exposed filter works, an exposed sort is missing). Plus, not a checklist row
but the Problem statement's own named symptom: the broken admin-entity
listings in §3, and the broken admin-builder behavior in §4.**

Since Part 3, rows 7 and 17 work: 12 rows work outright, and 3 are missing
(4, 19, 20; 4 and 20 still share one root cause).

## 2. What each works-but-undocumented or missing row needs, and why

### Works but undocumented

**Row 2 (tag/category page).** `FilterOperator::HasTagOrDescendants`
(`types.rs:483-485`) plus a `display.routes` entry whose one
`GatherRouteParam` names `tag_category` (`types.rs:1008-1028`) is the whole
mechanism: the route resolves a slug to a tag id before the gather ever runs
(`routes/gather_routes.rs:178-205`), and `GatherService::tag_url`
(`gather_service.rs:619-641`) lets a template build the reverse link without
knowing which gather or query parameter serves it. No shipped migration
demonstrates it; `listing_settings_test.rs` is the only place it is
exercised end to end.

**Row 3 (author's posts).** `GatherRouteParam { user: true }`
(`types.rs:1022-1027`) resolves an account name in a path segment to that
account's id — its own doc comment gives the example `/blog/author/{user}`
— before an `author_id equals {url_arg}` filter ever runs. No shipped
migration or route uses it, and (before this audit) no test did either.

**Row 5 / 12 (related items by shared tag).** `ContextualValue::CurrentItemField`
(`types.rs:681-690`) combined with `HasAnyTag`/`HasTag` reads the current
page's own item fields (`QueryContext::current_item_fields`,
`types.rs:738-741`) and keeps the filter unsatisfiable — not unconstrained —
when there is no current item or the item carries no value, so a "related by
tag" tile never widens into "every item" by accident. Proven in
`gather_current_item_test.rs`; no shipped tile configuration uses it.

**Row 6 / 18 (table of contents; a referenced item).** `IncludeDefinition`
(`types.rs:695-711`) with `singular: false` and its own `sorts` is a table of
contents: a plural, batched sub-query (one query regardless of how many
parent rows), matched on `parent_field`/`child_field`, ordered however the
include's own `display`/`sorts` says. `singular: true` is the "referenced
item" shape. Each included row goes through the same pipeline a top-level
gather does — `resolve_row_urls`/`resolve_row_authors` included — so it
carries its own `title` and `url` with no extra enrichment to write. No
shipped example of either shape exists; `plugin-query-surface.md`'s own
worked example of a table of contents (`DOCS_SQL`, §10) is for a *plugin's
own table*, not content, which is a different code path (`execute_for_plugin`,
`PluginScope`) and not evidence this shape is exercised for `item`.

**Row 11 (category + descendants).** Already has a real test
(`category_reference_test.rs::gather_finds_an_item_by_an_ancestor_tag`); it
simply has no doc pointing a site builder at it.

### Missing

**Row 4 / 20 (year archive; date group).** A literal, pre-computed epoch
range filters `created` correctly (`GreaterOrEqual`/`LessThan` with
`FilterValue::Integer`), and a numeric `UrlArg` string even compares
correctly, because `FilterValue::as_i64` (`types.rs:627-634`) parses it before
`query_builder.rs:762-768`'s `GreaterOrEqual` arm chooses the numeric path
over the string one. What is missing is any way to turn a single URL segment
("2026") into the *pair* of epoch bounds a year needs: there is no
"date-bucket" or "year" operator, so a config-only `/archive/{year}` route has
nothing to call. `gather_capability_audit_test.rs` proves the one half that
works and the one half that does not: passing the bare year through as if it
were itself the epoch bound selects nothing useful (both fixture years match
`created >= 2020`, the year number, not a timestamp). A per-month/per-year
*group* is additionally blocked by row 19: `Aggregation` is refused on
content (`types.rs:195-197`), so even "list the years with posts, with a
count" cannot be built as a summary query over `item`.

**Row 7 / 17 (teaser list with images; file URL + alt text).** The item page
already resolves a `FieldType::File` value into `{id, url, filename, mime,
alt}` — `ItemService::referenced_files`, `item_service.rs:2128-2179` — in two
batched queries (`managed_file_refs`, `servable_files`) regardless of how
many file fields or files the one item names. Gather's row pipeline has no
equivalent: `resolve_row_urls` and `resolve_row_authors` are the only two row
enrichments it runs (`gather_service.rs:1510-1516`), so a gather's row still
carries the bare `file_managed` id for every row, proven directly in
Part 1's
`gather_capability_audit_test.rs::a_gather_row_carries_only_the_bare_file_id_no_url_or_alt`.
A second, independent defect makes a hand-written workaround impossible too:
`QueryRelationship.local_field`/`foreign_field` join on a literal base-table
*column* (`add_joins`, `query_builder.rs:556-578`) — the same JSONB-extraction
step that lets a `filters`/`fields` entry read `"fields.field_photo"` is never
applied to a join condition, so a relationship to `file_managed` keyed on a
File field fails outright with `column item.fields.field_photo does not
exist`, proven in
`gather_capability_audit_test.rs::a_manual_relationship_cannot_join_on_a_jsonb_field_value`.
`file_managed` itself already has everything needed — `uri`, `filename`,
`filemime`, and `alt_text` (added by
`crates/kernel/migrations/20260818000001_add_file_alt_text.sql`) — there is
simply no enrichment pass that reaches it from a row.

**Fixed in Part 3.** `GatherService::resolve_row_files` runs after
`resolve_row_authors` and gives every item row `files.<field>`, the item
page's `{id, url, filename, mime, alt}`, for each `File` field of the row's
type. It costs one query for the whole page (5 statements for a one-row or a
twenty-row page before, 6 for either after; that it does not grow with the
files is held by
`gather_row_files_test.rs::twenty_photos_cost_what_one_shared_photo_does`),
not the two the sketch below estimated: the second, `servable_files`, loads
the referencing items and checks each one's access, and a gather row has
already passed that check. So a file is given to a row only when that row's
item references it (or to an administrator), a stricter form of the
any-referencing-item rule `/files/{path}` applies. A file a row names but its
item does not reference is left out
(`::a_file_the_rows_item_does_not_reference_is_left_out`). The relationship
gap stays, and stays proven, but no listing in this checklist needs it now.

**Row 19 (counts).** Already tracked: `docs/BACKLOG.md:129` (BL-30,
`G-NO-GATHER-AGGREGATION`). `Aggregation` (`group_by`, `aggregates`, `having`,
`distinct`, `types.rs:198-232`) is refused whenever the base is `item` or a
record type (enforced wherever the validator checks `Aggregation::is_set()`;
exercised directly in `gather_language_test.rs::summaries_are_refused_on_content`),
because a content row's visibility is decided one at a time, after the query,
by item access and field visibility (`types.rs:195-197`) — a SQL `COUNT`
would count rows or fields a viewer may not see. This is a deliberate design
constraint, not an oversight.

**Row 21 (random order).** `SortDirection` (`types.rs:769-773`) has exactly
two variants, `Asc` and `Desc`. There is no third. A migration's JSON asking
for `"direction": "random"` fails to deserialize outright (proven in
`gather_capability_audit_test.rs`), which is the right failure mode (loud,
not silently falling back to ascending) but still leaves "ten random posts"
with no path through Gather alone.

**Row 22, the sort half (exposed sort).** `QuerySort` (`types.rs:753-764`)
carries `field`, `direction`, `nulls` — nothing else. There is no
`exposed`/`exposed_label` to parallel `QueryFilter`'s (`types.rs:429-434`),
and no `resolve_exposed_sorts` to parallel `resolve_exposed_filters`
(`gather_service.rs:2071-2096`). Writing the keys anyway in a definition's
JSON is not an error; they are simply absent after the next round trip,
proven in `gather_capability_audit_test.rs::an_exposed_sort_has_nowhere_to_live_on_quersort`.

## 3. The broken rows (B331)

Two independent gates run in series for every site gather
(`run_definition_inner`, `gather_service.rs:1303-1310`):
`validate_definition_with` (a denylist of secret-bearing tables,
`GATHER_DENIED_TABLES`, `gather_service.rs:3222-3250`), then
`check_base_table` (`gather_service.rs:3187-3213`), which accepts only
`base_table == "item"` or a resolved `record_type` — *anything* else, however
safe, is refused with "base table '{table}' is not a content table". This
is not conditional on the table actually being dangerous: `comment`,
`url_alias` and `category` are kernel tables with no secret column, and
`url_alias`/`file_managed` are already trusted as relationship join targets
(`GATHER_JOIN_TABLES`, `gather_service.rs:3253-3261`) — but a *base* table
answers differently from a *join* table, and only `item`/a record type may be
a base.

This reaches real, already-registered gathers, not a hypothetical:

| query_id | file:line | `base_table` | Outcome on Part 1 | Now (Part 2) |
|---|---|---|---|---|
| `core.url_aliases` | `gather_service.rs:2810-2840` | `url_alias` | refused by `check_base_table` | fixed: `administer site` |
| `core.comment_list` | `gather_service.rs:2787-2809` | `comment` | refused by `check_base_table` | fixed: `administer comments` |
| `comment_admin_list` | `plugins/trovato_comments/migrations/001_seed_gather_queries.sql:6-10` | `comment` | refused by `check_base_table` | fixed: `administer comments` |
| `category_admin_list` | `plugins/trovato_categories/migrations/001_seed_gather_queries.sql:6-10` | `category` | refused by `check_base_table` | fixed: `administer categories` |
| `redirect_admin_list` | `plugins/trovato_redirects/migrations/002_gather_queries.sql` | `redirect` | refused by `check_base_table` | fixed: `administer redirects` |
| `audit_log_admin` | `plugins/trovato_audit_log/migrations/002_gather_queries.sql` | `audit_log` | refused by `check_base_table` | fixed: `view audit log` |

**Fixed in Part 2.** `GATHER_ENTITY_TABLES` (`gather/types.rs`) names these
five tables, each with the permission its own admin screen takes.
`check_base_table` accepts one only for a viewer holding that permission,
when the gather runs (so includes and tiles are gated too, and a declared
weaker permission cannot replace it), and never joined to `item` or
`item_translation`. The rows skip the item access pass and the row
`url`/`author` enrichment, as a plugin's own table does, and a table with no
`stage_id` is read whole whatever `stage_aware` says, as `host::query`
already does for a plugin's own table, so the four seeds needed no
migration. Two things the original sketch below missed: the plugin seeds
declare no permission, so a gather over `comment` fell back to the
`access content` baseline, and simply widening `check_base_table` would
have published the moderation queue (and the audit log's IP addresses) to
every visitor; and an entity base joining `item` would have read item titles
and fields past item access. Proven in
`crates/kernel/tests/gather_entity_table_test.rs`
(`a_declared_permission_does_not_replace_the_tables_own`,
`an_entity_table_may_not_join_item`,
`a_stage_aware_definition_over_an_unstaged_table_reads_it_whole`,
`every_seeded_admin_listing_runs_for_an_administrator`); the two B331 tests
that recorded the defect in `gather_capability_audit_test.rs` are gone with
it. Query count: 0 before (refused before any query), 2 after (the SQL count
and the page window), the same as a plugin's own table.

A public "recent comments" listing is still not possible: it would need each
comment's item to pass item access, a second access path. It is a follow up
(§5), not part of this fix.

Reproduced directly (no plugin fixture needed; `comment` and `category` are
kernel tables) in Part 1's
`gather_capability_audit_test.rs::b331_a_non_item_base_table_is_refused_even_when_safe`;
since Part 2, `gather_entity_table_test.rs::every_seeded_admin_listing_runs_for_an_administrator`.

A second, independent defect sits right behind the first and would surface
the moment `check_base_table` is widened: **none of the four plugin-seeded
migrations above set `"stage_aware": false`**, and it defaults to `true`
(`types.rs:71`, `#[serde(default = "default_true")]`). `comment` and
`category` have no `stage_id` column at all. Part 1's
`gather_capability_audit_test.rs::b331_the_stage_aware_default_would_break_these_tables_too`
built the SQL `GatherQueryBuilder` emits for `category_admin_list`'s own
definition shape and runs it directly: it references `stage_id` and Postgres
refuses it outright. A fix that only widens `check_base_table` trades one
500 for another; both must move together.

(Two more built-in gathers, `core.roles` (`base_table: "role"`,
`gather_service.rs:2841-2863`) and `core.content_types`
(`base_table: "content_type"`, `gather_service.rs:2864+`), hit the same wall
and stay broken after this fix — deliberately. `role`/`roles` is in
`GATHER_DENIED_TABLES` by design (permission-adjacent), and `content_type` is
not even a real table (the kernel table is `item_type`; this entry has always
been dead). Neither maps to a row in the ordinary-content-site checklist
above, so §5 lists them as a follow-up rather than fixing them here.)

## 4. An additional broken finding: the admin builder silently drops exposed-filter metadata

Not a checklist row on its own, but it undermines row 22 (an exposed filter a
visitor can change) badly enough to rank alongside the broken rows above.
`readFiltersFromDOM` (`static/js/gather-builder.js:370-384`) rebuilds
`definition.filters` from scratch from the DOM on every save, and only reads
`field`/`operator`/`value` per row — there is no `exposed` checkbox,
`exposed_label` field, or widget picker anywhere in `gather-builder.html`.
Opening **any** existing gather that has an exposed filter in this builder —
`comment_admin_list`'s "Status", `core.url_aliases`'s "Path", either quoted
in §3's migrations — and saving any unrelated change (adding a sort, say)
silently strips `exposed`/`exposed_label`/`widget` from every filter. This is
the opposite of the precedent the same builder sets for shapes it cannot
show at all (`filter_groups`/`Aggregation` refuse to save rather than drop
silently, `BUILDER_CANNOT_SHOW`, `gather_admin.rs:67-70`). Separately, the
operator dropdown (`BUILDER_OPERATORS`, `gather_admin.rs:86-98`) offers
`not_contains`, which is not a `FilterOperator` variant at all
(`types.rs:447-499`) — selecting it produces JSON that fails to deserialize.
Ranked in §6; not fixed in this series (§6 explains why).

## 5. Follow-ups: out of scope for this series

Recorded here with a design sketch, per the task's instruction to stop adding
fixes rather than reach for a schema redesign, a new query-language feature,
or more than one new host function:

- **A date-bucket operator** (row 4/20, the remaining half after this
  series' image fix). Sketch: a new `FilterOperator` variant, say
  `YearEquals`, whose SQL is `EXTRACT(year FROM to_timestamp(field)) = value`
  for a base `created`/`changed` column, or the JSONB-text equivalent for a
  date field stored as `"YYYY-MM-DD"`. This is a genuine new query-language
  feature (a new comparison shape, not reusable from existing operators), so
  it is out of scope here.
- **Grouping/counting on content** (row 19, BL-30). The tracked direction is
  computing a count from the viewer's visible scan rather than in SQL — a
  second execution strategy for `Aggregation` when the base is `item`, which
  is a schema-level decision about how an aggregate's access semantics work,
  not a small addition.
- **A random sort** (row 21). A `SortDirection::Random` variant is small on
  its own, but `ORDER BY random()` defeats keyset/offset pagination
  (different random order per page request) and interacts with the access
  over-fetch loop (`fetch_access_filtered`) in a way that needs its own
  design, not a one-line enum addition.
- **An exposed sort** (row 22). Smaller than the above, and a real
  candidate for a future series: `QuerySort.exposed`/`exposed_label` plus a
  `resolve_exposed_sorts` alongside `resolve_exposed_filters`. Left out of
  this series' fixes to keep each pull request to one gap; ranked in §6.
- **The admin builder's exposed-filter data loss and phantom operator**
  (§4). Real and worth fixing, but it is admin-interface surface
  (`static/js/gather-builder.js`, `gather-builder.html`,
  `gather_admin.rs`) rather than the kernel path the rest of this series
  touches, and fixing it well means adding the missing controls, not just
  stopping the silent drop — a larger, separately-scoped change.
- **A public comment listing** (found in Part 2). Comments are now readable
  by Gather only behind `administer comments`. A "recent comments" block for
  visitors needs each comment's item to pass item access (and the comment
  its own `status`), a second access path over a non-item table. Sketch: a
  `comment` base whose rows run through `fetch_access_filtered` keyed on
  `item_id` instead of `id`, with `status = 1` pushed down for viewers
  without `administer comments`.
- **`core.roles`/`core.content_types`** (§3's parenthetical). Left broken on
  purpose: `role` is correctly denylist-adjacent, and `content_type` names a
  table that does not exist. Fixing either is either a security question
  (should a roles listing exist at all) or dead-code removal, neither of
  which is an ordinary-content-site listing gap.

## 6. Ranked gaps

Ordered by how many ordinary sites hit it, broken first:

| Rank | Gap | What a site does today instead | Smallest kernel fix | Query cost | Security surface | Belongs in Gather? |
|---|---|---|---|---|---|---|
| 1 (broken, **fixed in Part 2**) | B331: `check_base_table` refuses safe non-item admin-entity tables (§3) | Nothing: the registered gather 500s; `comment_admin_list`/`category_admin_list`/`core.url_aliases` are unusable | Done: `GATHER_ENTITY_TABLES` (`comment`, `url_alias`, `category`, `redirect`, `audit_log`) accepted by `check_base_table`, routed through the no-item-access-pass path a plugin's own base uses; an unstaged table read whole | 2 queries (count + window), the same as a plugin's own base | Each table read only with its admin screen's permission, enforced when the gather runs (a declared permission adds to it); no join to `item`/`item_translation`; `GATHER_DENIED_TABLES` still wins | Yes: squarely Gather's existing job |
| 2 (missing, **fixed in Part 3**) | Row 7/17: no row-level file URL/alt enrichment, and relationships cannot join on a JSONB field at all | A site either shows no image, or a template reaches into `/files/` by hand-building a path from an id it cannot resolve | Done: `resolve_row_files`, after `resolve_row_authors`, gives each row `files.<field>` as `{id, url, filename, mime, alt}` for its type's `File` fields | 1 query for the whole page (5 statements before, 6 after, for one row or twenty) | A file only for a row whose item references it, or for an administrator: the `/files/{path}` rule, applied to rows that already passed item access | Yes: the same pattern as `resolve_row_authors`, no new query-language feature |
| 3 (broken) | §4: the admin builder destroys exposed-filter metadata on save | A site avoids the admin builder for any gather with an exposed filter, editing `gather_query.definition` directly instead | Out of scope this series (§5) | — | — | Admin-interface surface, not the kernel path |
| 4 (missing) | Row 22: no exposed sort | A site ships one gather per sort order, or lives with a fixed order | Out of scope this series (§5): `QuerySort.exposed`/`exposed_label` + `resolve_exposed_sorts` | — | — | Yes, but sized for its own series |
| 5 (missing) | Row 4/20: no date-bucket operator | A site hand-computes epoch bounds per year/month at config time (static, not dynamic from a URL segment) | Out of scope this series (§5): a `YearEquals`/date-bucket `FilterOperator` | — | — | Yes, but a genuine new query-language feature |
| 6 (missing) | Row 19: counting refused on content (BL-30) | A site shows a pager total instead of a per-group count | Out of scope this series and BL-30's own (a second `Aggregation` execution strategy for content) | — | — | Undecided per BL-30 — a real design question, not a small addition |
| 7 (missing) | Row 21: no random sort | A site sorts by a manually-maintained "weight" or "promote" field instead of true randomness | Out of scope this series (§5): interacts with pagination and the access over-fetch loop | — | — | Needs its own design |

## 7. What this series fixes, in order

1. **B331** (rank 1, done in Part 2): widen `check_base_table`, behind each
   table's admin permission, reading an unstaged table whole. Fixes
   `core.url_aliases`, `core.comment_list`, `comment_admin_list`,
   `category_admin_list`, `redirect_admin_list`, `audit_log_admin`.
2. **Row 7/17** (rank 2, done in Part 3): `resolve_row_files`, the batched
   image/file enrichment.
3. **Last pull request**: document every works-but-undocumented row (§2) in
   the Gather docs, with the definition/template snippet that does it, and
   fix the seven stale `/item/{{ row.id }}` links in
   `docs/tutorial/templates/` to use `row.url`/`conf.url`/`spk.url` (§
   "Starting point").
