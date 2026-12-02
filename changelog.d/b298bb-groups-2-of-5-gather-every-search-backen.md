Group access now applies inside every query that lists items, not only
Gather's ([#420](https://github.com/jeremyandrews/trovato/pull/420)). Search
(the search page, `GET /api/v1/search`, the AI chat retrieval and the MCP
search tool), the Pagefind export and native search index, `GET
/api/v1/items`, `GET /api/v1/items/{type}`, the item autocomplete, the MCP
`list_items` tool and `/sitemap.xml` build their SQL with the same group
predicate the item check answers from. Before, search and the REST lists
fetched a grouped item first and dropped it after the query, so their pages
came up short and their totals counted items the viewer could not see, and
the sitemap listed every published item, private group content included.

A search total now counts what its pages show, and a group that grants a
viewer an unpublished item makes that item findable, as the item page already
showed it. The sitemap and the static search index list only what an
anonymous outsider may view. The extended `group_access_agreement_test`
checks every one of these surfaces, totals included, against the item check
over the B298a matrix.

The lists the predicate is built from are cached per user in Redis, keyed by
a hash of the group types and the user's site roles, and narrowed to the
group types and individual roles the user actually holds, so a user in no
group of a type skips that branch of the predicate. A membership or
individual role change invalidates only that user's entry; saving or deleting
a group type, or deleting one of its groups, invalidates the entries computed
with that type. Nothing is invalidated site wide, and no group id is written
into the SQL. Sites with no group types run exactly the SQL they ran before.

`ItemService::list_filtered`, `ItemService::title_prefix_candidates` and
`Item::list_filtered`/`Item::count_filtered` take a group predicate argument
(`None` for the old behaviour), and `SearchVisibility` has a `group` field.
