# Trovato Design: Gather Query Engine

Gather is Trovato's query engine. A gather is a stored definition (a base
table, filters, sorts, relationships and a display) that the kernel turns into
one SQL statement, runs for the current viewer, and renders through a Tera
template. It is shaped this way so that listings, feeds, JSON endpoints, tiles
and plugin queries all share one definition format and one set of access rules,
and so that SQL is always built as a syntax tree with bound values and never
by joining strings from a definition.

---

## What a gather is

A stored gather is a `GatherQuery` (`crates/kernel/src/gather/types.rs`),
kept in the `gather_query` table:

| Part | Holds |
|---|---|
| `query_id`, `label`, `description` | Its machine name and the words an administrator sees. |
| `definition` | A `QueryDefinition` as JSONB: what to read. |
| `display` | A `QueryDisplay` as JSONB: how to show it. |
| `plugin` | The owner, `core` or the plugin that installed it. |
| `created`, `changed` | Unix timestamps. |

A gather arrives from a plugin migration, from a `gather_query.<id>.yml` file
through `config import`, or from the admin gather builder.

### The definition

A `QueryDefinition` has these parts. Every one but `base_table` is optional.

| Key | Meaning |
|---|---|
| `base_table` | The table to read: `item` (the default), a registered lightweight record type, or an admin entity table. See [What a gather may read](#what-a-gather-may-read). |
| `record_type` | Names a lightweight record type, which the service resolves to the record's table and field map. |
| `item_type` | Restricts an item gather to one content type. |
| `fields` | The columns to project. A `fields.` prefix reads a key of the item's JSONB `fields`, and a `table_alias` reads a joined table. A `label` names the key a `fields.` value takes in the row. An item gather's keys may be named like an item column, but not start with `_access_`: that prefix is the kernel's, and such a gather is refused when it is saved and when it is run. |
| `filters`, `filter_groups` | The conditions. See [Filter groups and aggregates](#filter-groups-and-aggregates). |
| `group_by`, `aggregates`, `having`, `distinct` | Summaries of the base rows. |
| `sorts` | Order, with optional `nulls` placement. A sort with `"as_listed": true` (on `field: "id"` only) orders the rows by their place in the gather's `id` `in` filter values, fixed or contextual: see [In the order listed](#in-the-order-listed). |
| `relationships` | Joins and `exists` subqueries. See [Filtering on related tables](#filtering-on-related-tables). |
| `includes` | Named sub-queries nested into each result row. |
| `stage_aware` | Whether the base table has a `stage_id` column. True by default; false for tables such as `users` or `role`. |
| `access` | A permission needed to run the gather at all. |
| `network_wide` | On a hosted network, marks a gather that deliberately lists every site's rows. Fields that comment types add are hidden in it from everyone but an administrator of the network. |
| `kinds` | The kinds of item a gather over `item` lists, by name: `content`, `comment`, `tag`, `form`, `profile`. Absent or empty is `["content"]`, so a stored gather without the key lists content only. A name of an invalid shape is refused when the definition is validated and an unregistered name (not a row of `item_kind`) when the gather is saved. A row of another kind than content is decided by its kind's own access rule: a gather of `comment` alone shows each comment its item's page would show, and beside `content` it adds none. A `Link` field of a comment or a profile that names an item reads as empty for everybody in filters, sorts, parts of the value, joins, includes and filter choices, and a comment that holds one, or a value its type has no field for, is without fields in a filter or a sort on the whole of `fields`; a row of the comment or the profile itself shows the link to who may open the item. A gather over another base table ignores it. The query builder adds the predicate as literal SQL (`item.kind = 0`, or `item.kind IN (SELECT code FROM item_kind WHERE name IN (...))` for an explicit list), beside the stage and status conditions. |

A filter has a `field`, an `operator`, a `value`, and optionally `exposed`
with an `exposed_label` and `widget`, which turn it into a control the visitor
fills in. The operators are `equals`, `not_equals`, `contains`, `starts_with`,
`ends_with`, `greater_than`, `less_than`, `greater_or_equal`, `less_or_equal`,
`in`, `not_in`, `is_null`, `is_not_null`, the tag operators `has_tag`,
`has_any_tag`, `has_all_tags` and `has_tag_or_descendants`,
`full_text_search`, `semantic_similarity`, `exists`, `not_exists`, and
`custom`, which a registered gather extension handles. `contains`,
`starts_with` and `ends_with` match case insensitively.

A value is a literal or a contextual value resolved at query time:
`current_user`, `current_time`, `current_date`, `url_arg` (a query string
parameter), `current_item` (the id of the item the page shows) and
`current_item_field`. When there is no current item, or the field is empty,
a filter naming one matches nothing. It never drops out, so a tile asking for
"the other articles" cannot list every article.

The `display` holds the `format` (`table`, `list`, `grid` or a custom
template name), `items_per_page` (the site's setting when absent), the pager
(`enabled`, `style`, `show_count`, `zero_based`), `empty_text`, `header`,
`footer`, a `canonical_url`, route aliases such as `/topics/{slug}`, and an
optional RSS and Atom `feed`. The display layer replaces `format` with a
spread and a row lens or row fields ([display.md](display.md#4-spreads)).

## Building the query

`GatherQueryBuilder` (`crates/kernel/src/gather/query_builder.rs`) turns a
definition into SQL with SeaQuery, which builds a syntax tree and binds
values. It is made for one request: the definition, the stages to read, and
optionally the viewer, the language and the site (tenant). Its steps run in a
fixed order:

1. **Select.** Project the requested fields. An item gather then always
   projects the base item's `id`, `type`, `status`, `author_id`, `stage_id`
   and `kind` as well, under names of the kernel's own (`_access_id`,
   `_access_type` and so on). Everything that decides about a row (item
   access, the page scan, a page anchor, field access, an export's cursor)
   reads only those, and they are removed before the row is returned. So a
   field called `author_id` or `id` is a value the row shows and nothing more.
2. **From and overlays.** Read the base table. When a language other than the
   default is read and the content translation plugin is enabled, left join
   the published translation items of that language and prefer the translated title
   and fields. When a stage
   other than Live is read, left join that stage's pending revisions.
3. **Joins and relationships.**
4. **Filters.** Each filter and filter group becomes a condition. A value that
   cannot constrain, such as an empty list or an absent URL argument, is
   handled by rule, and a custom operator with no registered handler yields
   `FALSE` rather than widening the result.
5. **Access predicate.** The part of item access that SQL can express is added
   as a mandatory condition for the viewer (see below).
6. **Stage, site and type.** Restrict `stage_id` to the stages being read,
   `tenant_id` to the request's site, and `type` to `item_type`.
7. **Grouping.** Apply `group_by`, `having` and `distinct`.
8. **Sorts and window.** Order, then `LIMIT` and `OFFSET`. An item gather's
   sort, and any gather's sort on related tables, ends with the base `id` in
   the direction of the last sort (ascending when there is none), so that
   tied rows keep one order on every page. A grouped or distinct gather keeps
   its own order, since the base `id` is not in scope for it.
   With no explicit sort, a semantic search orders by similarity.
   An "as listed" sort orders by each row's place in the `id` filter's
   values, which is a total order, so no tie breaker follows it.

`build_count` builds the matching `COUNT(*)`, and `build_window` builds any
offset and limit, which the access pass below uses.

Table, column and alias names come from a definition, so each passes
`is_safe_identifier` before it reaches SQL, and a failure restricts the result
instead of widening it.

### Reading a field

A `fields.` path reads a key of `item.fields`. The stored value may be a bare
value or a `{"value": ...}` wrapper, so the reader coalesces both. A field the
type declares as a number is read as `numeric`, so a range comparison is
numeric. A field declared as a list, such as a category reference, is read as
JSON and tested by containment. A field the type does not declare is read as
text, or as a number when it is compared with one.

### In the order listed

A hand picked list keeps the order its editor chose: a sort
`{ "field": "id", "direction": "asc", "as_listed": true }` orders the rows by
their position in the values of the gather's first top level `id` filter with
the operator `in`, read after contextual values are resolved, so a list from
`current_item_field` (the ids an item's reference field holds) keeps the
field's order. A `url` filter, which a read turns into an `id` filter, is
moved after the gather's own filters first, so it never takes that place. The
builder emits `array_position(ARRAY[...]::uuid[], item.id)`,
the expression the semantic relevance order uses; the ids are typed `Uuid`,
whose spelling is hex digits and hyphens only. `desc` reverses the list. The
position is unique per row, so pages never overlap or skip. A gather with the sort
and no such filter, or the sort on any field but `id`, is refused when it is
saved. A stored sort without the key reads and writes exactly as before: the
key is written only when it is true. In the gather builder it is the sort
direction "In the order listed", offered on an `id` sort while the gather
filters on id with "in".

### Tag filters

The four tag operators read a `CategoryReference` field, stored as an array
of tag ids. `has_tag`, `has_any_tag` and `has_all_tags` test array containment.
`has_tag_or_descendants` runs a recursive CTE over `category_tag_hierarchy`
from the chosen tag down and tests whether the field holds any tag it finds.

### Tag pages by cursor

A tag page, a gather over `item` of content only, read on Live, newest first
(`created` descending, then `id`), with no relationship joins, exactly one `has_tag` filter on a top level field
that holds tags in the item type, and a `status` equals 1 filter at the top
level, is read from `item_tag_index` instead (BG11 part 7), when it is a
site's gather (a plugin's keeps its numbered pages), shows from the first row
(no display offset) and is read on its first page or from a cursor. A gather without the status filter, which may list
unpublished items to those who can see them, keeps the counted path.
`item_tag_index` holds one row per published Live content item and tag it
holds, with the item's `created`, and every item write keeps it in the write's own transaction. The
page reads it by keyset, `(created, item_id) < ($c, $i)` in the order of the
index `item_tag_index_listing (tag_id, created DESC, item_id DESC)`, a batch
of the page and one more entry at first, doubling with each further batch; each entry is joined to the gather's
own query narrowed to that item, so every other filter and the projection
apply, and each row is decided by `check_access`. It stops when the page and
one more visible row are found, the index ends, or the scan cap is reached.
The index entries read are bounded by the page for a rare and a common tag
alike, whatever the cursor's depth.

The page has "Previous" and "Next" links, each carrying a cursor in
`page_at` (`a.<created>.<id>` reads on from an entry, `b.<created>.<id>` back
from it), and no page numbers and no total: no `count(*)` runs, and the page
never says that rows the viewer cannot see exist. A page the scan cap stopped
short links "Next" from the last row it shows, and shows no link when it
shows no row, so a link never names a row the viewer may not see. The JSON API answers such a
page with `next` and `previous`, each `{"page": 1, "page_at": ...}`, with
`next_page_at` and `prev_page_at` in its pager, and a `total` that is only
the rows shown, marked `total_is_lower_bound`.

`has_tag_or_descendants` keeps the counted path: its tags are a subtree,
which one index range does not hold. So does any other tag page shape (oldest
first, on a stage, network wide, several tag filters).

### Access in the query

Item access is decided one item at a time by `ItemService::check_access`
(see [the content model](Design-Content-Model.md#item-access-one-rule)). A
gather cannot ask it of every row in SQL, so what it does depends on whether
SQL can hold the whole answer (`PagePath::choose` in
`crates/kernel/src/gather/access.rs`).

**No plugin's vote can count: one count and one page query.** When no plugin
active on the site implements `tap_item_access`, which the kernel reads from
the tap registry in memory, or when one does and the reader is a visitor its
vote cannot matter to (below), the answer is the site rule
(`access::sql::site_rule_sql`) and the group predicate, both exact in SQL. The
gather puts them in its
`WHERE`, takes `total` from `build_count` and the rows from one page query in
the same snapshot, and scans nothing. The total and the pager cover the whole
listing, and `total_is_lower_bound`, `access_capped` and `page_at` never
appear. Field visibility is applied to the page as below. The proof is
`a_page_without_an_access_plugin_is_filter_then_paginate` in
`crates/kernel/tests/gather_counted_page_test.rs`, which compares random
gathers and viewers with `check_access`;
`a_page_where_a_plugin_votes_is_filter_then_paginate` in
`crates/kernel/tests/gather_counted_votes_test.rs` does the same on a site
whose plugin votes every way there is. The count reads one
entry of `idx_item_listing_count` for every row it counts, and the rows
themselves where group rules apply or the gather filters on another column.
Page N skips the rows before it. Both grow with the listing, and a read that
outlasts the gather's statement timeout (10 seconds) fails rather than showing a
partial count.

**Whom a vote cannot matter to.** An anonymous visitor who holds `access
content`, when nothing can open a draft to them: no role grant beyond the
published items (`view any content`, `view any {type}`, `view {type} content`)
and no group role that shows drafts to the anonymous (any such group type counts
for every listing that may hold grouped content). A group rule decides a
governed item, and the published fast path every other published one, before the
plugins are asked; and the scan would read published content alone for this
visitor, so no plugin is ever asked about a draft. That last test is one
function, `GatherQueryBuilder::scan_reads_published_only`: the scan narrows its
query by it and `PagePath::choose` reads it, so the two cannot disagree. This
holds on a stock site, where `trovato_blog` and `trovato_media` vote. A plugin's
unpublished grant to such a visitor opens the item's own page and leaves it out
of listings.

**Otherwise: the access scan.** Any plugin that votes sends every other
reader's item gathers to the scan, whatever their type: a manifest's `[access]`
table says which fields a plugin reads, not which types it votes on. Those
readers are everyone signed in, administrators included, a visitor without
`access content`, who sees the published items a plugin grants, and a visitor a
draft may be open to, whose drafts a plugin's vote shows or hides. Four reads
take the scan whether or not a plugin votes, because the SQL does not decide
them: a gather that is not `stage_aware` and a read naming a stage that does not
exist (unless the viewer is an administrator), an anonymous read of an Internal
stage, and a gather that lists media items to a viewer who does not see them
all. A tag page read by cursor (above) is neither: it counts nothing.

On the scan path the query carries a predicate that is an over approximation of
what the viewer may see: group rules, and `status = 1` for an anonymous viewer
whose roles give nothing beyond the published fast path. The rows that come back are then
decided by `check_access`. Because the check can drop rows, the service reads
the candidates' access columns in rank order, in one query up to a scan cap
(`GATHER_ACCESS_MAX_SCAN`, 1000 by default), decides each, and counts the
visible ones. The `total` and the pager are that count, and page N starts at
the raw position of the visible row that opens it, so pages neither repeat
nor skip a row. Past the cap the count is of what was scanned: it is a lower
bound, and it never counts a row the viewer cannot see. Field visibility is
applied to the projected fields afterwards.

### The options of an exposed filter

A `dynamic_options` filter lists the values its field holds, and a
`category_select` filter the terms in use, each with its parents. Both lists
come only from items the viewer may open on the stages the request reads
(B436), so a value or a term held only by a private group's item, a draft or an
item on another stage is not offered to someone who may not see it. The rule is
built once for the page, by `GatherService::facet_access`
(`crates/kernel/src/gather/facet.rs`), from the pieces the results are read by:
the gather's kinds, the stage list, the site rule (`access::sql::site_rule_sql`)
and the group predicate. All three option queries add it, on their indexed paths
too: `fetch_distinct_values`, `fetch_faceted_distinct_values` and
`fetch_faceted_reachable_tag_ids`.

- **Plugins.** The rows a `tap_item_access` plugin may decide are put to the
  plugins once a page, at most 1,000 of them. Past that the lists leave all of
  those rows out: an option may be missing, none is revealed.
  A row whose answer cannot be read is left out the same way.
- **Fields.** A field the viewer may not see offers nothing, its allowed values
  included, and its value in the address does not narrow the other lists. In a
  gather of every type, the items of a type that hides the field, or a field
  that narrows the list, are left out of it.
  The question is put about the type, with no item: a `tap_field_access` plugin
  that hides a field on some items only must also hide it when it is asked with
  no item, or that field's values are offered.
- **Two filters on one vocabulary** each list the terms their own field holds.
- **A fixed `status`.** A gather with its own `status` filter offers the values
  of items with that status, so a listing of published items never offers an
  editor a draft's value.
- **Other active filters** narrow a list as before.
- **At most 200 values** are listed. When a field holds more, the filter says
  "Only the first 200 values are listed."
- **A gather over something else than items** lists its vocabulary whole: no
  item holds its values.
- **A media gather** reads the media rule in SQL, which leaves out a media item
  that only a group or another stage opens to the viewer. That rule does not
  ask the plugins about the item that uses the media: a value can be offered to
  a viewer whose grants open an unpublished item, from media used by that item
  alone, where a plugin denies them the item. The results leave the media out.

A list read with no other filter active is cached for five minutes, under the
site, the item type, the field and the text of the whole rule (the stages and
what the viewer's grants give them), so two viewers share a list only when the
same items are open to both. Two things can change while that text stays the
same, so a list they shaped is never cached: a signed in viewer's group
memberships, when a group type holds the item type, and a plugin's answers. A
cached list can name a value for up to five minutes after the last item holding
it was hidden, deleted or edited. A page rendered in those minutes and kept by
the page cache or a CDN (`PAGE_CACHE_TTL`, `EDGE_CACHE_S_MAXAGE`) names it for
as long as that page is kept, unless a later write purges it.

An allowed value list of a `List` field is the field's configuration, not a
list of what items hold, and is shown whole to a viewer who may see the field.

### Paging guarantee

For every viewer, data set, sort and page size, page N of an access checked
gather holds exactly the rows that page N of "drop every row `check_access`
denies, then paginate" holds, in the same order, and `total` is that
visible count; or the page says it could not, by one of two labels.

The rest of this section is about the access scan. A page read by one count
and one page query meets the guarantee with no bound and no label.

The bounds are `GATHER_ACCESS_MAX_SCAN` (1000), the most candidates one
request counts, and `GATHER_ACCESS_FETCH_FACTOR` and
`GATHER_ACCESS_MAX_ROUNDS`, which size the windows that read the page's
rows. No request counts more than `max_scan` candidates, and none reads
more than `max_scan` whole rows.

Placing page N needs the count of visible rows before it, which one request
can only take over its first `max_scan` candidates. A page whose start lies
within that is linked by number alone (`?page=N`). Past it, the pager link
carries a `page_at` anchor, a fact the page that drew the link learned: "the
viewer sees V rows up to and including row G, and the next K candidates are
hidden", where G is a row the viewer can see and K is a whole number of
scans. The next request looks up where G now stands among the candidates
(the position is never taken from the link), asks `check_access` about G
again, and counts on from there, so a reader who follows Next or Previous
goes past the first `max_scan` candidates and through the whole listing, a
bounded scan at a time. The anchor is bound to the query and the viewer by a
digest. One made for another query or viewer, or whose row G is gone or
hidden, is ignored and the page is counted from the first candidate. An
anchor never changes what `check_access` answers; it only chooses where
counting starts, and it tells the viewer nothing a capped page would not.
The digest is not a signature: a viewer who edits the count in their own
link can misplace only their own page.

Each request decides at most `max_scan` candidates: the windows that read
the page's whole rows never reach past the candidates its counting scan
covered. The scan and the windows read one snapshot (the transaction is
`REPEATABLE READ`), so a row committed while a page is being read cannot
shift the positions the windows read from those the scan counted.

What a viewer sees at the bounds:

- `total_is_lower_bound`: the count stopped at the scan cap before the
  candidates ran out. The pager offers the next page, lists no page it has
  not counted, and says "at least", as does the wrapper's summary line.
- `access_capped`: the page is short because a bound stopped the read, not
  because the rows ran out. Its rows are still rows of the right page, in
  order, never rows of another page. Its Next link asks for the same page
  again, counted on from where the scan stopped, so the rest of the page
  follows. A page asked for by number alone, far past the cap, comes back
  empty and capped rather than guessed, with the same link.

The JSON API's page carries the same facts beside `data` and `total`:
`total_is_lower_bound`, `access_capped`, and `next` (`page`, and the
`page_at` to send with it) whenever `page + 1` alone is not the way on.

What the guarantee does not cover:

- It holds for a listing that does not change while it is read. An item
  added, removed, re-sorted or made visible or hidden between two requests
  shifts later pages, as it does for any page numbered listing; an anchor
  whose row G moved is still honoured from G's new place.
- The tie on the item id makes the order total for an item gather that
  yields one row per item. A gather whose relationship joins yield several
  rows for one item still orders those rows only as the database chooses.
- A grouped (aggregated) gather gets no tie breaker: its rows are groups,
  not items, and ordering them by an item id is not defined.

The model is `crates/kernel/src/gather/paging.rs`: `PagePlanner` makes every
paging decision and `GatherService::fetch_access_filtered` only runs the SQL
it asks for. `filter_then_paginate` there is the reference, and the property
test `a_page_is_filter_then_paginate` compares them over random candidate
lists (up to 5,000 rows, any visibility, clustered or not, page sizes 1 to
100, every page, every link a page offers, and a reader following Next to the
end). `crates/kernel/tests/gather_paging_ties_test.rs` walks a real gather
whose rows all tie on the sort.

The guarantee is now proven in Lean (B400b), for a page asked for by number
alone. `verification/Trovato/GatherPaging.lean` models the planner step for
step, with visibility the Lean access rule's decision on each row's facts, and
`verification/Trovato/GatherPagingTheorems.lean` proves, for every data set,
viewer, page size, page number and scan cap: page N is exactly page N of
"filter, then paginate" in `ORDER BY key, id` order wherever the scan reaches
the page, and past that it is a prefix of that page flagged `access_capped`
with a lower bound `total` (`paging_equivalence`, `paging_past_cap`); no row
the decision denies is returned (`no_denied_row_escapes`); pages 1 to K laid
end to end are a prefix of the visible rows with no row twice
(`no_skip_no_repeat_prefix`); and the item rebuilt from the access columns is
decided as the full item is (`reconstruction_sound`), for every projection
list: no name, label or `fields.` path in a gather changes which item a row is
taken for. `verification/Trovato/FieldFilterTheorems.lean` proves, for every
gather's own field list, that no field the viewer may not read survives the
field filter, through `item.*`, a whole `fields` projection or any explicit
`fields.x` key. `crates/kernel/tests/gather_lean_differential_test.rs`
holds the Rust planner and field filter to the models. A `page_at` anchored
page is held to the guarantee by the property test above, not by the proof.
See [verification/README.md](../../verification/README.md#gather-paging-and-the-field-filter-b400b).

A gather over a record type or one of the admin entity tables has no item
access. A record type with a published column is restricted to published rows
in SQL, and an entity table is gated by a permission, described next.

## Running and rendering

`GatherService` (`crates/kernel/src/gather/gather_service.rs`) runs a
definition: it resolves record types, semantic similarity and `url` filters,
builds the SQL, runs it inside a transaction with a statement timeout, applies
the access pass, loads `includes`, and returns a `GatherResult` with the rows,
`total`, `page`, `per_page` and `total_pages`.

A viewer reaches a stored gather in these places:

- `/gather/{query_id}`, and a gather's own `canonical_url` and route aliases,
  render HTML. The page draws the gather through its spread (`list`, `grid`,
  `table`) inside the kernel wrapper (`gather/spread.html`: title, exposed
  form, header, summary, rows or empty text, pager, footer), each row through
  a lens or as fields through looks; a display with only a `format` is read
  as a spread. A gather with its own `gather/query--{query_id}.html`, or a
  theme's `gather/query--{format}.html` for a display that names no spread,
  keeps rendering that template as before. See [display.md](display.md),
  section 4.
- The display may also name `exposed_sorts` (the fields a visitor may sort
  by, as `?sort=` and `?order=`, anything else meaning the gather's own sort)
  and an `offset` (rows skipped before the first page).
- `/api/v1/query/{query_id}/execute` returns JSON, `/api/v1/queries` lists the
  gathers the caller may run, and `POST /api/v1/gather/query` runs an unsaved
  definition for an administrator.
- A declared `feed` serves RSS and Atom.
- A tile, a page builder gather reference, a route alias, the MCP tools and a
  plugin through the `query` host interface run the same pipeline. A tile and
  a page builder reference fetch only the rows they show: their row count is
  the page size the gather runs with.

Gather definitions and distinct value lists are cached in memory per server
and cleared across servers by the `Gather` cache generation. Result rows are
not cached, because they depend on the viewer.


## Gather Access

A gather definition may carry `access.permission`. When it does, every path that
serves the registered gather (its page and aliases, route aliases, feed, JSON API,
query listing and the MCP tool) calls `gather::authorize_gather` before running
the query, and menu drawing calls it for any menu link whose address serves the
gather. A lightweight-record gather that declares no permission requires
`access content`. This is a gate in front of the query; item access still filters
the rows of a gather the viewer may run. The plugin author's view is in
[Gathers that require a permission](../plugin-development.md#gathers-that-require-a-permission).

## What a Gather May Read

A site gather's `base_table` is `item`, a registered lightweight record type
(named by `record_type`), or one of the admin entity tables in
`GATHER_ENTITY_TABLES` (`gather/types.rs`). Anything else is refused before a
query runs, and a table on `GATHER_DENIED_TABLES` (accounts, credentials,
tokens, permissions, secrets and the logs that record them) is refused
whichever list names it.

The kernel registers one record type of its own, `category_term`, over
`category_tag`, so a gather can list the terms of one category. Its rows carry
`id`, `title` (the term's name), `weight`, `slug`, `description` and `url`.
The `url` is the page of the gather route that maps the term's category
through `tag_category`, else `/api/v1/tag/{id}`; an alias whose source is that
address replaces it. Such a gather must carry a top level `category` equals
filter on the base table, bound to one value, on save and on every run,
because every category's terms share the one table. On a site host it lists
that site's terms only. A category owned by a plugin lists only for the
viewers the category API shows it to.

An admin entity table is read only by a viewer holding the permission its own
admin screen takes. That permission is checked when the gather runs, so it
applies to a gather's page, its includes and its tiles alike, and
`authorize_gather` asks for it before then, so a page or API request without
it is refused rather than failed. A declared `access.permission` is required
as well, never instead of it:

| `base_table` | Permission | Has stages |
|---|---|---|
| `comment` | `administer comments` | no |
| `url_alias` | `administer site` | yes |
| `category` | `administer categories` | no |
| `redirect` | `administer redirects` | no |
| `audit_log` | `view audit log` | no |

An entity row has no item access of its own (a pending comment is not an
unpublished item), so the permission is the whole grant: the rows are read
like a plugin's own table, counted in SQL, with no item access pass and no
row `url` or `author`. For the same reason an entity table may not join
`item` or `item_translation`, whose rows that pass would have filtered. A
table with no stages is read whole whatever `stage_aware` says; `url_alias`
has stages and honours it (the shipped `core.url_aliases` sets it to `false`
to list every stage's aliases). These listings are for the people who
administer the table; a public "recent comments" list is not one of them.
The comment moderation queue, for example:

```json
{
  "base_table": "comment",
  "filters": [
    {"field": "status", "operator": "equals", "value": null,
     "exposed": true, "exposed_label": "Status"}
  ],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

## Plugin Queries

A plugin runs a definition through the `query` host interface
(`GatherService::execute_for_plugin`): the same pipeline, for the request's
viewer, read stages and language, which the plugin cannot set. A definition
over `item` cannot set `stage_aware = false`; one over the plugin's own table
reads it with no viewer semantics. Includes and `semantic_similarity` are
refused, and the bounds are 100 rows, 32 filters, 8 sorts and 3 relationships
under a 5 second statement timeout. A filter on the pseudo-field `url`
(`equals` or `in`) is resolved to `id in (...)` against `url_alias` for the
read's stages and language, for any gather. The design and its reasons are
[plugin-query-surface.md](plugin-query-surface.md).

## Filter Groups and Aggregates

`filters` are ANDed. `filter_groups` add parenthesised groups, each ANDed with
the rest, which join their own `filters` and nested `groups` with `and` (the
default) or `or`, at most three deep:

```json
"filter_groups": [{"conjunction": "or", "filters": [
    {"field": "type", "operator": "equals", "value": "blog"},
    {"field": "fields.featured", "operator": "equals", "value": "true"}
]}]
```

A member that places no constraint, such as an empty `in` or an absent URL
argument, is true: an `and` group drops it, and an `or` group holding one
places no constraint. Grouped filters go through the same resolution as
top-level ones, including category hierarchies, custom operators, contextual
values and `url`. Exposed and `semantic_similarity` filters are top-level only.

`group_by`, `aggregates`, `having` and `distinct` summarise the base rows:

```json
"group_by": ["item_id"],
"aggregates": [{"function": "count", "label": "votes"},
               {"function": "sum", "field": "score", "label": "total"}],
"having": [{"field": "votes", "operator": "greater_or_equal", "value": 2}],
"sorts": [{"field": "total", "direction": "desc"}]
```

- Each row holds the `group_by` columns and one key per label.
- The functions are `count`, `sum`, `min`, `max` and `avg`. `count` with no
  field is `COUNT(*)`.
- `having` compares a label with a number.
- Sorts name a `group_by` column or a label.
- The total counts groups.
- Columns are plain base-table columns, and a grouped definition sets no
  `fields`.

These clauses are refused on `item` and on record types. Their rows are
decided one at a time after the query, by item access and field visibility,
so an aggregate would count or sum what the viewer may not see. In practice
they are for a plugin's own tables, through the `query` interface.

The admin gather builder has no control for either shape. It refuses to save
a gather that carries one, rather than drop it; such a gather is changed where
it is defined.

## Filtering on related tables

A gather can ask "items whose author I follow", "items I bookmarked", "items in
a group I belong to" and "sort by a related count" as config. Each compiles to
one SQL statement over indexed columns, with the current user as a value.

A relationship has a `mode`:

- `join` (the default) is a SQL join on `base.local_field =
  alias.foreign_field`. A to-many join multiplies rows, so use it for to-one
  tables.
- `exists` never joins. It compiles to `EXISTS (SELECT 1 FROM <table> AS
  <alias> WHERE <on> AND <conditions>)`, so counts and paging stay exact.

Other relationship keys, all optional:

| Key | Meaning |
| --- | --- |
| `conditions` | Filters on the relationship's own table, with the usual operators and values, including `current_user`, `url_arg`, `current_item` and `current_time`. In the `ON` clause for `join`, in the subquery `WHERE` for `exists`. |
| `local_table` | The alias `local_field` belongs to (default the base table). An `exists` alias here nests this relationship inside that subquery. |

An `exists` relationship is used from `filters` or a `filter_groups` entry as
`{"field": "<alias>", "operator": "exists"}` or `"not_exists"` (no `value`).
One that no filter names is ANDed at the top level. Limits: 3 `join`
relationships, 8 `exists` relationships, nesting depth 3.

A filter or a sort can read a `join` alias with `table_alias`, the same name
and meaning as on a select field. An `exists` alias is only a predicate and is
refused there. A sort on related tables ends with a tie breaker on the base
table's `id`, in the direction of the last sort, so paging is stable (as an
item gather's sort always does).

The anonymous viewer is the nil uuid: `current_user` resolves to it and keeps
constraining, so a feed scoped to the viewer is empty for them, never all rows.

The SQL below is what the builder prints (`gather_relationship_sql_test.rs`
asserts it, and the rows). The `test_` tables in the examples are that test's
fixtures, standing in for a site's own tables.

**Follow feed**, items whose author the current user follows, newest first:

```json
{
  "base_table": "item",
  "stage_aware": false,
  "filters": [{"field": "status", "operator": "equals", "value": 1}],
  "relationships": [{
    "name": "f", "target_table": "test_follow", "mode": "exists",
    "local_field": "author_id", "foreign_field": "followed_id",
    "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]
  }],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

The `EXISTS` form below is the general statement, which the builder emits for a
deep page or a definition the keyed read (next example) does not cover. A
shallow page of this very definition is the keyed read.

```sql
SELECT "item".* FROM "item" WHERE "item"."status" = '1'
  AND EXISTS(SELECT 1 FROM "test_follow" AS "f"
             WHERE "f"."followed_id" = "item"."author_id"
               AND "f"."follower_id" = '<viewer uuid>')
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```

*In the builder.* Add a relationship, name it `f`, choose "Only when a matching
row exists", pick the follow table from the table select and fill the two
fields. Under the row, "Add condition" with the field `follower_id`, "Equals" and
the value source "Current user". Add a sort on `created`, descending, with
"Table" left on the base table. No filter names `f`, so it applies on its own.

**Followed author or bookmarked item, excluding one author.** Three `exists`
relationships (`f` follows, `bm` bookmarks, `nb` matches the author to
exclude), an OR group for the first two and a `not_exists` for the third:

```json
{
  "base_table": "item",
  "stage_aware": false,
  "relationships": [
    {"name": "f", "target_table": "test_follow", "mode": "exists",
     "local_field": "author_id", "foreign_field": "followed_id",
     "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]},
    {"name": "bm", "target_table": "test_bookmark", "mode": "exists",
     "local_field": "id", "foreign_field": "item_id"},
    {"name": "nb", "target_table": "test_follow", "mode": "exists",
     "local_field": "author_id", "foreign_field": "followed_id",
     "conditions": [{"field": "followed_id", "operator": "equals", "value": "<excluded author uuid>"}]}
  ],
  "filter_groups": [{"conjunction": "or", "filters": [
    {"field": "f", "operator": "exists"},
    {"field": "bm", "operator": "exists"}
  ]}],
  "filters": [{"field": "nb", "operator": "not_exists"}],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item"
WHERE (NOT EXISTS(SELECT 1 FROM "test_follow" AS "nb"
                  WHERE "nb"."followed_id" = "item"."author_id"
                    AND "nb"."followed_id" = '<excluded author uuid>'))
  AND (EXISTS(SELECT 1 FROM "test_follow" AS "f"
              WHERE "f"."followed_id" = "item"."author_id"
                AND "f"."follower_id" = '<viewer uuid>')
       OR EXISTS(SELECT 1 FROM "test_bookmark" AS "bm"
                 WHERE "bm"."item_id" = "item"."id"
                   AND "bm"."user_id" = '<viewer uuid>'))
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```


*In the builder.* The relationships, their conditions and the `not_exists`
filter on `nb` can all be built: with an `exists` relationship present, a
filter's operator menu gains a "Related rows" group, and choosing one turns the
field into a select of those relationships. The OR group is a filter group,
which the builder cannot show, so this gather is built in its config file.

**Items in a group the current user belongs to**, chained with `local_table`:

```json
{
  "base_table": "item",
  "stage_aware": false,
  "relationships": [
    {"name": "gc", "target_table": "test_group_content", "mode": "exists",
     "local_field": "id", "foreign_field": "item_id"},
    {"name": "gm", "target_table": "test_group_member", "mode": "exists",
     "local_table": "gc", "local_field": "group_id", "foreign_field": "group_id",
     "conditions": [{"field": "user_id", "operator": "equals", "value": "current_user"}]}
  ],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item" WHERE EXISTS(SELECT 1 FROM "test_group_content" AS "gc"
                 WHERE "gc"."item_id" = "item"."id"
                   AND EXISTS(SELECT 1 FROM "test_group_member" AS "gm"
                              WHERE "gm"."group_id" = "gc"."group_id"
                                AND "gm"."user_id" = '<viewer uuid>'))
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```


*In the builder.* Add `gc`, then `gm`; on `gm` set "Joins from" to `gc`, which
the select offers because `gc` is an "Only when a matching row exists"
relationship that does not nest too deep. Then add the `user_id` condition under
`gm`.

**Sort by a related count**, through a `join` and `table_alias`:

```json
{
  "relationships": [{"name": "cnt", "target_table": "test_count",
                     "local_field": "id", "foreign_field": "item_id"}],
  "sorts": [{"field": "n", "table_alias": "cnt", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item"
INNER JOIN "test_count" AS "cnt" ON "item"."id" = "cnt"."item_id"
ORDER BY "cnt"."n" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```

The count query is `SELECT COUNT(*) FROM "item" INNER JOIN ...` with the same
join, which is one row per item because `test_count` is unique on `item_id`.

*In the builder.* Add a relationship, leave its kind on "Join", pick the count
table and fill the fields. On the sort row, set "Table" to `cnt`. The select
offers the base table and the joins, never an "Only when a matching row exists"
relationship; the sort then saves with `table_alias`.

**A page of the follow feed is read through its keys.** With `EXISTS` and
`ORDER BY created DESC LIMIT 20`, PostgreSQL walks the created index backwards
testing each row: fast when the followed authors post often, a scan of most of
the table when they rarely do, and its statistics cannot tell which. So when
the relationship's keys are one owner's (the registered table has a unique key
whose other columns the conditions pin to a value, here `(follower_id,
followed_id)` with `follower_id` pinned), every other relationship is an
`exists`, the sorts are plain base columns, and the window is at most 1,000 rows
deep, the builder reads the page from one index probe per key instead:

```sql
SELECT "item".* FROM "item" WHERE "item"."status" = '1'
  AND "item"."id" IN (
    SELECT "x"."id"
    FROM (SELECT "f"."followed_id" AS "key" FROM "test_follow" AS "f"
          WHERE "f"."follower_id" = '<viewer uuid>') AS "gather_keys"
    INNER JOIN LATERAL (
      SELECT "item"."created", "item"."id" FROM "item"
      WHERE "item"."status" = '1' AND "item"."author_id" = "gather_keys"."key"
      ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21) AS "x" ON TRUE
    ORDER BY "x"."created" DESC, "x"."id" DESC LIMIT 21 OFFSET 0)
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21
```

The probe's `LIMIT` is `offset + limit`. The rows are the same rows in the same
order; the work is bounded by the number of keys, whichever authors post. The
shape knows nothing about follows: any `exists` whose keys the registry says are
one owner's gets it. A deeper page, a count, an `exists` named by a filter
(`or` groups, `not_exists`) stay `EXISTS`. Measured at 1,000,000 items, 100,000
users and 500 follows each: [Relationship gathers at
scale](../benchmarks/gather-relationships.md). A relationship gather that sorts
and filters on `item.author_id` is served by the migration's
`idx_item_listed_author_published`; a plugin's own base table needs the matching index.

**Page two and the count** of the follow feed: page two is the same keyed page
(`LIMIT 40` per key, `LIMIT 20 OFFSET 20`), and the count is:

```sql
SELECT COUNT(*) FROM "item" WHERE "item"."status" = '1'
  AND EXISTS(SELECT 1 FROM "test_follow" AS "f"
             WHERE "f"."followed_id" = "item"."author_id"
               AND "f"."follower_id" = '<viewer uuid>')
```

**Private rows.** A relationship to a table with `OwnerIsViewer` always gets
the viewer's own rows, even when a condition names someone else. This `exists`
on `test_bookmark` with `{"field": "user_id", "operator": "equals", "value":
"<other user uuid>"}` compiles to both predicates, so it matches nothing:

```sql
SELECT "item".* FROM "item"
WHERE EXISTS(SELECT 1 FROM "test_bookmark" AS "bm"
             WHERE "bm"."item_id" = "item"."id"
               AND "bm"."user_id" = '<viewer uuid>'
               AND "bm"."user_id" = '<other user uuid>')
LIMIT 21 OFFSET 0
```

For the anonymous viewer, `<viewer uuid>` is the nil uuid
`00000000-0000-0000-0000-000000000000`, which owns no rows: a left join to
`test_bookmark` gets `ON "item"."id" = "bm"."item_id" AND "bm"."user_id" =
'00000000-0000-0000-0000-000000000000'`, and the follow feed returns no rows.
A condition with no usable value (a list, an absent URL argument) compiles to
`FALSE` rather than disappearing. A right join to a scoped table is refused,
since a right join keeps rows the scope removes from `ON`.

### Registering a joinable table

A gather may only reach tables in the joinable registry
(`trovato_kernel::gather::joinable`). The seven tables joinable before it
existed (`item`, `item_translation`, `category`, `category_tag`,
`category_tag_hierarchy`, `url_alias`, `file_managed`) are registered open. Kernel code registers another from Rust, as below. The kernel itself
registers no table beyond those seven, and a Wasm plugin cannot register one:
a plugin reaches its own tables through the plugin table allowlist.

```rust
register_joinable_table(JoinableTable {
    table: "test_bookmark".into(),
    // Columns a gather may read; None is every column.
    columns: Some(vec!["user_id".into(), "item_id".into()]),
    // Column sets that are unique. A `join` must bind one fully (the
    // foreign_field plus equality conditions) or the definition is refused.
    unique_keys: vec![],
    // Compiled into every ON clause or subquery that reads the table.
    row_scope: Some(RowScope::OwnerIsViewer { column: "user_id".into() }),
})?;
```

`RowScope` is `OwnerIsViewer { column }` (the column equals the viewer id; the
anonymous viewer matches nothing), `ColumnIsTrue { column }`, and
`Any(Vec<RowScope>)` (an OR). A scope is ANDed with the relationship's own
`conditions`, so a condition that names another user's rows finds none.
`GATHER_DENIED_TABLES` always wins: a denied table such as `users` cannot be
registered, and one registered by mistake is never found. A plugin's own
tables keep working through the plugin table allowlist, outside the registry.

One rule stands outside the registry, so no registration can take it away: a
row of `item` or `item_translation` that a relationship reaches is never an
account's profile nor a translation of one, for any viewer
(`GatherQueryBuilder::relationship_predicates`). SQL that a gather writes beside
a definition's relationships names its own tables with a space in the name
(`"the original"`), which no relationship can have, so none can take the place of
the row the rule reads.

Validation (`validate_definition_with`) checks every new key and names the
offending relationship: identifiers, known aliases, mode rules, the column
allowlist, unique keys, and the limits above.


## Stage-aware reads

An item gather reads the stages it is given: Live alone for a visitor, and
Live plus the chosen stage for a holder of `use stages`. The builder adds
`stage_id IN (...)` over those stages, which keeps one query shape for both
cases. When a stage other than Live is read, it also left joins that stage's
pending revisions (`stage_item_revision` joined to `item_revision`) and shows
the pending title and fields in place of Live's. Filters and sorts keep
reading the Live columns, so a gather in a stage finds the same rows as on
Live and shows the stage's version of each. A read of Live adds no join and
no condition. A table with no `stage_id` column is read whole, whatever
`stage_aware` says. The account of stage reads is in
[the content model](Design-Content-Model.md#reading-a-stage) and
[stage-workflow.md](stage-workflow.md#8-reading-a-stage-b69-part-3).

## Indexes for field queries

Items keep their fields in one JSONB column. A GIN index on the whole column
serves containment, but not a comparison, a sort or a text match on one key.
So a gather that filters or sorts on a field of a large content type needs an
index for that field, and the kernel builds it:

- A field is marked by its "Filterable and sortable" setting, or
  automatically while a registered gather filters or sorts on it.
- The kernel keeps the marked fields' values in `item.filter_values`, a small
  JSONB copy refreshed by a trigger on every write of `type` or `fields`, and
  builds a B-tree on each field's reader, ordered with `created`, for items of
  that type. A list field such as a category reference is indexed by its
  elements with a GIN index.
- Marking a field queues an `item_field_index` job that fills the copy for
  existing items in short statements, builds the index with `CREATE INDEX
  CONCURRENTLY`, and shows its progress on the content type's fields page.
- Gather reads each field through one function, `field_sql::read`: from the
  copy once the field's index is ready, from `fields` before that and for any
  field not marked. Both give the same answer.

The cost of the approach is that a field with no index still works but reads
every item of the type. For most sites that is fine. For a site with
hundreds of thousands of items of one type, mark the fields that listings
filter or sort on. The reasoning and the measurements are in
[field-indexes.md](field-indexes.md).
