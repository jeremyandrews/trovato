Every gather-backed page, a listing like `/news` or `/learn`, could answer 404
for a few seconds once, about a minute after the kernel started, while an
aliased item page kept answering normally the whole time.

The root cause: `GatherService`'s registered-query cache carried a
time-to-live equal to the very interval the background task used to reload it,
so every query loaded at startup expired at the same instant the first reload
was scheduled to refresh them, and a request landing in the gap between that
expiry and the reload's database round trip found the registry empty and
404'd.

The fix drops that time-to-live. A cached query is now replaced or removed
only by an explicit write: the periodic reload, every save, and every delete.
A reader finds the query until the reload confirms it was deleted from the
database, and never meets a gap in between.
