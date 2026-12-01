Every gather-backed page, a listing like `/news` or `/learn`, could answer 404
for a few seconds once, about a minute after the kernel started, while an
aliased item page kept answering normally the whole time.

The root cause: `GatherService`'s registered-query cache carried a
time-to-live equal to the very interval the background task used to reload it.
Every query is loaded at startup and the reload timer starts a moment later,
so every entry expired just before the first reload began, and a request
landing between that expiry and the end of the reload's database round trip
found the registry empty and 404'd.

The fix drops that time-to-live. Entries no longer expire on a clock: the
periodic reload, every save and every delete replace or remove them, and the
reload drops a query deleted elsewhere even when another stored query fails to
parse. The reload interval now comes from the gather service's own
configuration.
