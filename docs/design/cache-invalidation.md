# Cache invalidation across servers

Each Trovato server keeps some data from Postgres in its own memory:
permissions, users, items, field access answers, content types, categories,
Gather queries, redirects, interface translations, menus, text formats,
themes, site settings, languages, tenant domains and group types. Each of
these is a cache *kind* (`CacheKind` in `crates/kernel/src/cache/generation.rs`).
This page says how a write on one server makes the others drop their copy,
and how long a server can serve the old value. `docs/deployment/multi-server.md`
covers the same mechanism from an operator's side.

## The mechanism

A write commits, clears its own server's copy of the kinds it touched, and
bumps each kind: it adds one to that kind's counter in the Redis hash
`cache:gen`. Every server polls the hash every 250 ms and clears a kind whose
counter differs from the value it saw last.

Comparing counters is not enough when Redis loses data. A Redis restarted
without persistence starts the hash from nothing; a replica promoted after a
failover may lag the old primary by a few bumps; an evicted or deleted key
starts again too. A few bumps later the counter can be back at exactly the
value a server last saw, and that server keeps what it has. So each poll also
reads two things that change whenever the hash could have gone backwards:

- **The hash's epoch**, a random number in the field `_epoch`. A poll writes a
  new one with `HSETNX` when the field is missing, in the same transaction as
  the read. A lost hash comes back without it, so it gets a new epoch.
- **Redis's `run_id`** (`INFO server`). Every Redis process has its own, so a
  restart or a promoted replica answers with a new one. This is what catches a
  failover: the replica holds a copy of the old epoch.

A different epoch or run id than last time clears every kind on that server.

A bump that fails (Redis unreachable when the write's bump is sent) is not
dropped. The writing server records that it owes a bump for that kind, and
its own poller sends what it owes before its next successful read. It is
recorded rather than retried on a timer because the poller is already the
thing that finds out when Redis answers again, and a set of owed kinds holds
at most one entry per kind however many writes failed.

## Invalidation guarantee

After a write commits, every server stops serving the value it replaced:

- **within one poll interval (250 ms) of the write's bump**, while Redis is
  reachable;
- **within two poll intervals of Redis answering again**, after an outage, a
  restart or a failover: the writer's poller sends what it owes on its first
  successful poll, the other servers see it on their next one, and a restart or
  failover clears every kind outright;
- **within the cache's own time limit** while Redis stays unreachable from a
  server (`CACHE_TTL`, and five minutes for users, items and categories).

Assumptions: one Redis endpoint that every server talks to, so after a
failover no server keeps writing to the old primary; a write's bump runs
within the poll interval it was made in. A write that does not go through a
server (SQL by hand, a restore) bumps nothing: use `trovato cache clear`.

What it does not cover: a load that read the old row before the write
committed and stores it after the clear. That race is inside each cache, not
in the generations, and is bounded by the cache's time limit.

## Where it is checked

- `verification/tla/CacheGenerations.tla` models N servers, K kinds, writes,
  bumps that can fail, polls, local clears and time limits, and a Redis that
  can go unreachable, restart empty, fail over to a replica lagging up to L
  bumps, or lose the hash. Its invariant `BoundedStaleness` is the guarantee
  above. `CacheGenerations.cfg` (two servers, one kind, lag two) is the design
  the code implements and passes; the `CacheGenerations_*.cfg` files are the
  design before B405 and each design missing one of the three parts, and each
  fails with a counterexample.
- `verification/tla/EdgeCacheDrain.tla` does the same for the CDN purge drain
  (`docs/deployment/cdn.md`).
- `scripts/tla-check.sh` runs TLC on all of them, with a pinned
  `tla2tools.jar`; CI's `TLA+ model check` job runs it.
- `crates/kernel/tests/cache_test.rs` checks the code against a real Redis:
  `a_hash_emptied_and_bumped_back_to_the_seen_value_clears_the_other_server`
  and `a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect`.
