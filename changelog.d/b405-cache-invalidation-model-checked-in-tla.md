A write could stay invisible on other servers until their caches expired, up
to five minutes, after Redis lost data. Each server cleared a cache when that
cache's counter in the Redis hash `cache:gen` differed from the value it had
last seen, so when Redis restarted empty, failed over to a replica that lagged,
or lost the hash, a few writes could bring a counter back to exactly that value
and the server kept what it had. The hash now carries a random epoch, set with
`HSETNX` when it is missing, and each poll also reads Redis's `run_id` and
`master_replid`, so a restart, a failover or a failback to an earlier primary
is noticed; a different epoch, run id or replication id clears every cache on
that server. A poll is one round trip and one transaction. A bump that fails
because Redis is unreachable is no longer dropped: the writing server owes it
and sends it on its first successful poll. A server reads the generations
before it fills any cache, so a write that lands while it starts is seen, and
clears everything on its first read if it could not. A cache whose reload from
Postgres failed after a bump was marked cleared anyway and kept its old
entries until the next write; the clear is now tried again on every poll until
it takes. Every server now stops serving a replaced value within one poll
interval (250 ms) of the write's bump, within two of Redis answering again
after an outage, restart, failover or failback, and within its cache time
limit only while Redis stays unreachable. Redis must allow `INFO` for the
site's user for a failover to be noticed.

The CDN purge drain dropped a purge whose plugin failed (a trap, a time limit,
or an error such as a failed queue push), and dropped the whole pending set if
the admin request that ran a manual purge went away mid-dispatch. A failed
batch is now kept for the plugin that failed it and sent to it again by the
next drain, without resending it to plugins that took it, and a drain runs to
the end on a task of its own. Both designs are model checked with TLC
(`verification/tla/`, run by `scripts/tla-check.sh` and a new CI job), and
`docs/design/cache-invalidation.md` states the guarantee.
