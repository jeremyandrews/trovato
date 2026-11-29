Every gather-backed page, a listing like `/news` or `/learn`, could answer 404
for a few seconds once, about a minute after the kernel started, while an
aliased item page kept answering normally the whole time.

The root cause: `GatherService`'s registered-query cache carried a
time-to-live equal to the very interval the background task used to reload it,
so every query loaded at startup expired at the same instant the first reload
was scheduled to refresh them, and a request landing in the gap between that
expiry and the reload's database round trip found the registry empty and
404'd. The fix drops that time-to-live: the cache's entries are not bounded by
a clock at all now, only ever replaced or removed by the explicit write the
periodic reload and every save already do, so a reader always finds either the
query it asked for or, if it was genuinely deleted, the moment that deletion
was confirmed against the database, never an interval in between where it was
simply gone.
