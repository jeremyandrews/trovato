A write could stay invisible on other servers until their caches expired, up
to five minutes, after Redis lost data. Each server cleared a cache when that
cache's counter in the Redis hash `cache:gen` differed from the value it had
last seen, so when Redis restarted empty, failed over to a replica that lagged,
or lost the hash, a few writes could bring a counter back to exactly that value
and the server kept what it had. The hash now carries a random epoch, set with
`HSETNX` when it is missing, and each poll also reads Redis's `run_id`; a
different epoch or run id clears every cache on that server. A bump that fails
because Redis is unreachable is no longer dropped: the writing server owes it
and sends it on its first successful poll. Every server now stops serving a
replaced value within one poll interval (250 ms) of the write's bump, within
two of Redis answering again after an outage, restart or failover, and within
its cache time limit only while Redis stays unreachable.

The CDN purge drain dropped a purge whose plugin failed (a trap, a time limit,
or an error such as a failed queue push); the tags now go back into the pending
set for the next drain, with a warning. Both designs are model checked with TLC
(`verification/tla/`, run by `scripts/tla-check.sh` and a new CI job), and
`docs/design/cache-invalidation.md` states the guarantee.
