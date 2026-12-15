Plugin item listings go through the access rule. A new `item-api` host call,
`visible-items` (`host::visible_items` in the SDK), answers which of a list of
item ids the current viewer may open, in one batched check. The series
navigation and the book outline, tree and page counts use it, so a part or page
in a private group, unpublished or on an Internal stage is no longer titled,
linked or counted for a viewer who may not open it. Plugin authors who list
items with `query-raw` should do the same.
