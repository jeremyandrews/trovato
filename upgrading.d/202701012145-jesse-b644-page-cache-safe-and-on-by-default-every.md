## The page cache is on by default

**Who this affects:** every site that does not set `PAGE_CACHE_TTL`. Until
now it was off unless set; now, unset, anonymous HTML pages are kept in Redis
for 300 seconds and served to every server without rendering. A write that
changes a page purges it within about a second, so visitors see edits as
before; a page built from the clock alone (a relative date, a gather of
upcoming events, an account's "member for") may be up to 300 seconds old.
Signed in visitors, API responses and feeds are never cached.

**How to tell:** an anonymous `curl -sI` of an item page answers
`X-Trovato-Page-Cache: miss`, then `hit`.

**What to do:** to keep it off, set `PAGE_CACHE_TTL=0`. To keep it on, size
Redis: pages are never stored while Redis uses 75% of its `maxmemory` or more
(512 MiB or more with no `maxmemory`), so set `maxmemory` to what sessions need
plus what pages should have, over three quarters, with `maxmemory-policy
noeviction` (or `volatile-lru`, which spares the keys with no time to live).
Watch the `page_cache_stores_refused` metric and the warning the log gives
when storing stops. Pages stored by the previous release (`page:v1:` keys) are
never read and expire on their own. Behind a CDN, the tag header now names
each tag twice, as `<site id>/<tag>` and as `<tag>`, and purges name the same;
purge the CDN once after upgrading so no page cached under the old tags waits
out its `s-maxage`.
