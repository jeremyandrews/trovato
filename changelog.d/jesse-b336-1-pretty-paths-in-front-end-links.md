A search result now links the item's own address, not `/item/{uuid}`, and the
stock front page's promoted-item teasers do too; both had the same defect a
gather row's listing already had fixed.

`templates/search.html` and the promoted-items renderer built every link by
hand from the row's `id`, because neither had anything else to build one from.
`UrlAlias::canonical_urls_for_ids` is now the one place that resolves a page of
item ids to their addresses, aliased or `/item/{id}`, in a single query; the
gather service, the search route and the front page all call it, so a reader
never sees a bare UUID in a link a theme did not write itself.

The resolved address also now carries the request's language prefix, which no
caller added before: an aliased page linked from a gather row or a search
result under `/it/` pointed at the default-language address, and an unaliased
item's fallback link did too. The search form's own `action` had the same gap
and now carries the prefix as well.

Two more front-end links had the same defect: the redirect a comment form
posts back to after a submission, and an item reference in a page-builder
page. Both now resolve through the same helper too.

The search page pays for this with one more query, the same on every page of
results however many it shows: 15 statements on a cold anonymous search where
it was 14, and 11 warm where it was 10.
