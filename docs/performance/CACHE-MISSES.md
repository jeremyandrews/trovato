# Why warm pages missed the cache

Measured on a warm 10 thousand item site (`trovato generate --items 10000
--seed 1`), release builds, `SERVER_TIMING=all`. Each page was requested
twice untimed after a 200 request warm up, then once more; the table is that
last request, read from its `Server-Timing` header and from the per cache
`cache_hits_total` and `cache_misses_total` counters on `/metrics` before and
after it. Gets are hits plus misses over every cache in `CacheName`. The raw
figures are `benchmarks/results/TP12/cache-before-1.md`,
`cache-after.md` and `cache-before-2.md`.

## Where the misses were

| Page | Gets | Misses before | Misses after | `locale` gets | `locale` misses before | `item` misses before |
|------|-----:|-----:|-----:|-----:|-----:|-----:|
| item (anonymous) | 171 before, 169 after | 160 | 0 | 158 | 158 | 2 |
| front | 239 | 216 | 0 | 216 | 216 | 0 |
| category (`/blog/tag/topic-1`) | 237 | 217 | 0 | 217 | 217 | 0 |
| feed | 30 | 0 | 0 | 0 | 0 | 0 |
| `/admin/content` (signed in) | 799 | 737 | 0 | 737 | 737 | 0 |

Every other cache a warm page asks (`content_type`, `field_access`,
`gather_query`, `category`, `menu`, `permissions`, `template_suggestion`,
`user`) already hit on every lookup. The locale cache carried every miss but
the item page's two, which were the item cache.

## Classes

| Class | Example key | Decision |
|-------|-------------|----------|
| Negative lookup counted as a miss | `locale`: `en\0\0Search`, in English, where no string is translated | Fixed here. The cache holds every stored string of a loaded language, so "no translation" is an answer the cache gives, now counted as a hit. |
| Key never matches | `item`: the id of a category term, taken from a post's `field_tags` (a `RecordReference` to `category_term`) and loaded as an item | Fixed here. `resolve_page` skips references to category terms; the page shows terms through its category fields. The `select ... from item where id = any` that followed on every view is gone too. |
| Language not loaded | `locale`: a lookup in a language this server has not loaded yet | Correct by design. The cache cannot answer, so it is a miss, and the language is then loaded. |
| Cold start | the first request after a start or a cache clear, every cache | Correct by design. |

No key among these varies per request (a locale key is language, context and
source; an item key is its id), no generation is bumped by a read, and
nothing is written that is never read. No cache other than the two above
missed on a warm page, so no TTL or invalidation is involved.

## Why counting a known absence as a hit is safe

The change touches how a lookup is counted, not what is stored or returned,
so it serves no value it did not serve before. What it relies on is that a
loaded language's cache holds every stored string of it, which these paths
keep true on every server:

- A language counts as loaded only after all of its rows are in the cache. A
  load that fails leaves it unloaded (a miss, retried on the next request),
  and clearing the cache forgets the loaded languages with the strings.
- A load, a reload and an import take one lock (`writes`), so a reload cannot
  drop the rows a load is putting in, and an import cannot be overwritten by
  the older rows of a load that fetched before it.
- An import (`LocaleService::import_translations`, `trovato locale import`)
  and a plugin's write to `locale_string` bump the `Locale` cache
  generation; every server sees the bump and rebuilds the strings of every
  language it has loaded (`LocaleService::reload`). The importing server also
  updates its cache in place.

## Reading the numbers

`locale` exists only when the locale plugin is enabled, so the performance
test fixture, which does not enable it, shows no locale misses either way. On
its item page the term lookup is gone: warm goes from 13 statements, 15 cache
gets and 2 misses to 12, 13 and 0, and the `select ... from item where id =
any($)` statement leaves the item pages (anonymous and signed in, cold and
warm). No other page in the fixture changed.
