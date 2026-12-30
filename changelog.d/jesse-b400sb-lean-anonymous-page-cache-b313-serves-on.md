**The anonymous page cache has a Lean proof (B400s).**
`verification/Trovato/PageCache.lean` models the shared page cache of B313
step for step (its key, lookup, store gate, store and invalidation, each
split at its Redis calls, over any interleaving of many requests' lookups and
renders with writes, purges, stores and clears), and `verification/Trovato/PageCacheTheorems.lean` proves seven
properties of it: a stored page is served only to an anonymous `GET` or
`HEAD`; only a page the one shareability rule allows, within the size cap and
the path and query limits, is stored; requests that differ in tenant, scheme,
host, path or query never share a key, given no SHA 256 collision between
their two encodings;
once a purge of a tag is applied no page stored before it that carries the tag
is served; a render that began before a purge applied before its store is
never stored; `clear_everywhere` misses every page stored before it; and a hit
serves what the store that made its entry was given (no body for a `HEAD`)
with the edge cache headers of the miss that stored it. The edge cache
model's `decide` asks the one shareability rule, as the Rust does.
The edge cache model now names the two halves of the shareability rule, which
the page cache imports rather than restating. `trovato_spec --page-cache` runs
the model, and `page_cache_lean_differential_test` holds the Rust to it on a
real Redis; the Lean job starts Redis and runs it at 20,000 cases, and two
nightly jobs run half a million each. `verification/README.md` and `docs/deployment/cdn.md` list the
theorems, their assumptions, and the writes that record no purge, whose pages
stay stale until `PAGE_CACHE_TTL` ends.

The proof found one bug. A page whose handler or plugin sent `Vary` (a plugin
may set it) was stored, but a hit stores and replays no response header but
the content type and language, so it left only the edge layer's
`Vary: Cookie`: other headers than the miss that stored it, and one variant
served for every value of the header the page named, because the key does not
vary on it. The store gate never stores such a page now.

The page cache's lookup and store are each split at their Redis calls
(`PageCache::read` and `LookupRead::check`, `PageCache::prepare_store` and
`PreparedStore::commit`; `lookup` and `store` run both, unchanged), so the
differential test runs other requests between them as Redis can. A request
the page cache never serves no longer resolves its scheme through the
trusted proxy ranges, and a response the store refuses no longer copies the
render's tags.
