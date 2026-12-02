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

The REST lists, the
autocomplete, the sitemap and the static index still list published rows
only. On a site whose anonymous role lacks `access content`, the sitemap asks
the item check about each candidate. Saving or deleting a group type queues
its groups and their content for the static index, so a type made private
leaves the published index at the next drain.

What the predicate needs from each group type is cached per user and type in
Redis. Each entry's key carries a hash of the type's config and the user's
site roles, and two epochs: one for the user, replaced on their membership
or individual role changes, and one for the type, replaced when it is saved
or deleted or one of its groups is deleted. A change for one user or one
type therefore leaves every other entry in place. A cache fill that read
memberships before a change stores under the old epoch, where no later
listing looks. The lists are narrowed to the types and individual roles the
user holds, an entry's size does not grow with their number of groups, no
group id is written into the SQL, and nothing is invalidated site wide.
`CacheLayer::get_many` reads several keys in one round trip.

`ItemService::list_filtered`, `ItemService::title_prefix_candidates`,
`Item::list_filtered` and `Item::count_filtered` take an
`Option<&GroupPredicate>` (`None` for the old statement), so only SQL the
rule source built can reach them. `SearchVisibility` has a `group` field.
