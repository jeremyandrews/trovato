Filling the item field copy no longer queues the static search index, and a
site written by `trovato generate` has nothing to fill on its first start.

`item.filter_values` is a copy of the fields the item field indexes read; it
is not on any page. When a newly marked field filled that copy for a type's
existing items, every published item's row changed, and the search queue
trigger upserted a `search_index_queue` row for each one, so the next static
index update rebuilt pages whose text had not changed. A migration now makes
the trigger skip a write that changes the copy alone, before its function is
called, and the function ignores the copy as it already ignored
`search_vector` and `current_revision_id`. A write to a page field, the title
or the status still queues its item as before.

`trovato generate` used to insert its items before any field was marked, so
the copy trigger copied nothing and the first `trovato serve` filled every
generated item. It now marks the fields the site's types and gathers index
(`field_index::prepare`, which runs the same `reconcile` the server does)
before it writes an item, so each item's copy is written as it is inserted and
the first serve only builds the indexes.
