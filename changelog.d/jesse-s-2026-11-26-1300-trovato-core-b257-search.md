Search could not be narrowed or reordered: `/search` and `/api/v1/search` read
only `q` and the paging parameters, so `type=`, `group=` and `sort=` were
ignored and a site migrated from Drupal could not offer the search pages its old
site had. Both searches now take `type` (repeated, as `type=page&type=story`, or
a comma list, or both) and `sort` (`relevance`, the default, `newest`, `oldest`
or `title`; anything else is `relevance`, and a type the site does not have is
ignored rather than an error). The filter and the order are part of the one SQL
statement that counts and the one that fetches the page, after the access
predicate and after a plugin's grant, so a filter can only narrow what the
viewer may see, totals and pagers stay exact, and every order ends on the item id
so a page boundary never repeats or skips a result. The search page shows the
filter as a labelled fieldset of checkboxes (the types the visitor can find) and
the sort as a select, in a plain GET form that works without JavaScript, keeps
its values, and keeps every parameter in its pager links.

A plugin can now search too. The new `search-items` host call (SDK:
`trovato_sdk::host::search_items`, in the `item-api` interface) takes
`{query, types, item_ids, sort, offset, limit}` and returns
`{items: [{id, type, title, excerpt}], total}`. It runs as the user the plugin
is acting for and applies what `/search` applies: the `search content` and
`access content` permissions, the same visibility statement, and the per result
access check and body redaction, so a plugin never sees through it an item that
user could not see on the search page, and `total` counts after those checks.
`item_ids` restricts the search to a plugin's own grouping, for example the
posts of one group; more than 10,000 ids is refused with the new
`ERR_ITEM_SEARCH_IDS_TOO_MANY` (-66), never truncated. `limit` is at most 50.
The excerpt is HTML, text escaped and matches in `<mark>`. From cron or a queue
worker the call needs `item_background`, as the other item calls do. The Pagefind
browser search is a static index and takes no parameters; it is unchanged.
