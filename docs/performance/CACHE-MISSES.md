# Why warm pages missed the cache

Measured on a warm 10 thousand item site with `SERVER_TIMING=all`, release
binary from before this change, steady state after untimed requests. Gets are
hits plus misses summed over every cache in `CacheName`.

## Where the misses were

| Page | Gets | Misses | Of which `locale` gets | `locale` misses |
|------|-----:|-------:|----------------------:|----------------:|
| item (anonymous) | 171 | 160 | 158 | 158 |
| front | 239 | 216 | about 214 | 214 |
| category | 237 | 217 | about 215 | 215 |
| `/admin/content` (signed in) | 690 | 629 | 618 | 618 |
| feed | few | 0 | 0 | 0 |

The locale cache carried nearly every miss. The item page's two other misses
were the item cache.

## Classes

| Class | Example | Decision |
|-------|---------|----------|
| Negative lookup counted as a miss | `locale`: `en\0\0Search` in English, where no string is translated | Fixed here. The cache holds every stored string of a loaded language, so "no translation" is an answer, now a hit. |
| Key never matches | `item`: the id of a category term, taken from a post's `field_tags` (a `RecordReference` to `category_term`) and loaded as an item | Fixed here. `resolve_page` skips references to category terms; the page shows terms through its category fields. The `select ... from item where id = any` that followed every view is gone too. |
| Language not loaded | `locale`: a lookup in a language no one has loaded yet | Correct by design. The cache cannot answer, so it is a miss, and the language is then loaded. |
| Cold start | the first request after a start or a flush, every cache | Correct by design. |
| Start of a signed in session | `user`, `permissions` on the first request of a session | Correct by design here. How users load is a separate step. |

No key varies per request, no generation is bumped by a read, and nothing is
written that is never read, among the lookups listed above. Locale strings are
counted only; the change touches no stored value, so no invalidation path
changes. The locale cache is filled whole when a language loads and rebuilt
on import, which is where a string becoming translated shows up on every
server.

## Reading the numbers

`locale` exists only when the locale plugin is enabled, so the performance
test fixture, which does not enable it, shows no locale misses either way. On its item page the term lookup is gone: warm goes from 13 statements, 15
cache gets and 2 misses to 12, 13 and 0, and the `select ... from item where
id = any($)` statement leaves the item pages (anonymous and signed in, cold
and warm). No other page in the fixture changed.
