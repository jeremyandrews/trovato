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
- **Which Redis answers, in which role**: its `run_id` (`INFO server`), which
  every Redis process has its own of, so a restart (even one that reloads an
  old snapshot, epoch and all) answers with a new one; and its `master_replid`
  (`INFO replication`), which a server takes anew whenever it is promoted to
  primary. Together they catch a failover, where the replica holds a copy of
  the old epoch, and a failback to a process that was primary before, which
  still has its old `run_id`.

A different epoch, run id or replication id than last time clears every kind
on that server. The owed bumps, the epoch, both `INFO` sections and the hash go
in one transaction: one round trip per poll.

The server reads the generations once at startup, right after it checks that
Redis answers and before it fills any cache, and its watcher starts from that
baseline, so a write that lands while the caches fill is seen on the first
poll. If that read fails, the watcher clears every kind on its first
successful read instead.

A clear that does not take effect (a cache whose reload from Postgres failed,
so the old entries are still in use) is tried again on every poll until it
does, whether or not the counters change again.

Redis must allow `INFO` for the site's user. Where it does not (an ACL, a
managed Redis that blocks it), the poller warns once and goes on with the
epoch alone: a lost hash is still caught, but a failover that lost bumps is
not, and those changes wait out the caches' time limits.

A bump that fails (Redis unreachable when the write's bump is sent) is not
dropped. The writing server records that it owes a bump for that kind, and
its own poller sends what it owes with its next successful read. It is
recorded rather than retried on a timer because the poller is already the
thing that finds out when Redis answers again, and a set of owed kinds holds
at most one entry per kind however many writes failed.

## Invalidation guarantee

After a write commits, every server stops serving the value it replaced:

- **within one poll interval (250 ms) of the write's bump**, while Redis is
  reachable;
- **within two poll intervals of Redis answering again**, after an outage, a
  restart, a failover or a failback: the writer's poller sends what it owes on
  its first successful poll, the other servers see it on their next one, and a
  restart, failover or failback clears every kind outright;
- **within the cache's own time limit** while Redis stays unreachable from a
  server (`CACHE_TTL`, and five minutes for users, items and categories; for
  content types and gather queries, whose entries never expire, the interval
  of their periodic reload, `CACHE_TTL_CONTENT_TYPES` and
  `CACHE_TTL_GATHER_QUERIES`).

Each bound is timed from the write that made a cached value stale; a later
write does not extend it. The bounds run from Redis answering: a Redis slower
to answer than a poll interval counts as unreachable until it answers.
Assumptions: one Redis endpoint that every server talks to, so after a
failover no server keeps writing to the old primary; Redis allows `INFO`; a
reload from Postgres succeeds (one that fails is tried again each poll, and
the bound starts again when it succeeds). A write that does not go through a
server (SQL by hand, a restore) bumps nothing: use `trovato cache clear`.

What it does not cover: a load that read the old row before the write
committed and stores it after the clear. That race is inside each cache, not
in the generations, and is bounded by the cache's time limit.

## Where it is checked

- `verification/tla/CacheGenerations.tla` models N servers, K kinds, writes,
  bumps that can fail, polls, local clears and time limits, servers that fill
  their caches before their first read, and a Redis that can go unreachable,
  restart empty or from an old snapshot, fail over to a replica lagging up to
  L bumps, fail back to an earlier primary, or lose the hash. Its invariant
  `BoundedStaleness` is the guarantee above, timed from the write that made a
  cached value stale. A cell is one kind's cache for one site; the cells in
  `Scoped` are bumped through the stream, a log whose length a server
  remembers, the others by counters. `CacheGenerations.cfg` (two servers, one
  cell bumped through the stream, lag two; 25 million states, about six
  minutes) is the design the code implements and passes. Bounded to one cell:
  a second cell (two sites) did not finish in ten minutes on eight cores, and
  a cell does not read another's entries in this model. The counters of the
  whole kind bumps are unchanged by BG62 and keep the Redis tests below; the `CacheGenerations_*.cfg`
  files are the design before B405 and each design missing one of its parts,
  and each fails with a counterexample.
- `verification/tla/EdgeCacheDrain.tla` does the same for the CDN purge drain
  (`docs/deployment/cdn.md`).
- `scripts/tla-check.sh` runs TLC on all of them, with a pinned
  `tla2tools.jar`; CI's `TLA+ model check` job runs it.
- `crates/kernel/tests/cache_test.rs` checks the code against a real Redis:
  `a_hash_emptied_and_bumped_back_to_the_seen_value_clears_the_other_server`,
  `a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect`,
  `a_watcher_that_starts_while_redis_is_unreachable_clears_on_its_first_read`,
  `a_write_between_the_baseline_and_the_first_poll_is_cleared`,
  `a_clear_that_did_not_take_is_tried_again_without_a_new_bump`, and for the
  stream `a_bump_for_one_site_reaches_every_server_as_that_site_only`,
  `a_bump_for_one_site_that_fails_is_owed_and_arrives` and
  `an_unreadable_per_site_bump_clears_every_kind`. At the layer of the defect,
  `a_write_on_one_site_leaves_another_sites_cached_item_in_place` in
  `tenant_isolation_test.rs` (written without a database to run it on; see
  "What was not measured").
  `crates/kernel/tests/edge_cache_test.rs` does the same for the drain:
  `a_purge_the_plugin_failed_is_sent_again_by_the_next_drain` and
  `a_drain_whose_caller_stops_waiting_still_dispatches_what_it_took`.

## Invalidation per site

On a hosted install one server holds the caches of every site, keyed
`(site, key)` or with the site stored in the entry. Until BG62 a write
invalidated by *kind* for the whole install, so a write on one site emptied
every site's entries of that kind.

### Root cause

Two paths, and the second does the damage:

1. The **local clear** is already narrow for items and permissions: a write
   calls `ItemService::invalidate(id)`, which drops that one id from this
   server's item cache, and `PermissionService::invalidate_user`, which drops
   one user's entries. Only `clear_cache` and `invalidate_all` empty a cache
   whole.
2. The **bump** that follows is a counter for the whole kind, and every
   server's watcher answers a changed counter by clearing the whole kind,
   *the writing server's included* ("a bump clears the whole kind, including
   on the server that wrote"). So a write on site A, one item id, ends with
   every site's item cache empty on every server within one poll.

That is the measured figure the hosted tenancy design recorded (part 11,
`measure_a_thousand_sites`): a read only pass over 1,000 sites hits the item
cache every time, and with one write in ten reads the hit rate falls to about
1% (0.2% to 1.1% over five runs). The rejected alternative there, a per site
generation behind a lock on every read, was argued and not measured; the cost
it feared is not needed, as below.

### The mechanism

A write that belongs to one site calls `bump_tenant(kind, site)`. It adds an
entry `(kind, site)` to the Redis stream `cache:gen:scoped` (`XADD ... MINID ~
<ten minutes ago>`), and does **not** touch the counter. Each poll already
reads the hash in one transaction; it now also reads the stream from the id it
last saw (`XRANGE <id> + COUNT n`, plus `XREVRANGE + - COUNT 1` for the newest
entry), and the watcher calls the cache's clear with
`Invalidation::Tenant(kind, site)` for each distinct entry. The cache drops
that site's entries (`cache::drop_entries`, which removes each by its key) and
nothing else. A write that is not one site's (a counter bump, `bump`) still clears the
whole kind, as do operator actions on the main site, a catalogue or
template change, and anything not yet converted below.

Nothing is read on the hot path: the entries already carry their site, so a
read does the lookup it did before. What changed is the clear, which is
off the read path.

Every guarantee above holds for the stream the way it holds for the counters:

- **Owed bumps.** A scoped bump that cannot reach Redis is owed
  (`owed_scoped`) and sent, as the same stream entry, by the next successful
  poll in its transaction.
- **Baseline.** The baseline read takes the newest stream id in the same
  transaction as the counters; a watcher that starts from it misses nothing
  written after it. With no baseline the first read clears every kind.
- **Epoch, run id, replication id.** A change in any of them clears every kind
  and starts the stream over from its newest entry (`XREVRANGE`, read in the
  same transaction), so a stream lost, lagged or promoted behind a server's
  back cannot be mistaken for "nothing new".
- **Retry of a failed reload.** The watcher's retry set holds
  `Invalidation`s, so a scoped clear that did not take is tried again every
  poll.
- **A stream that was trimmed.** The writers trim entries older than ten
  minutes. A server whose two successful reads are more than five minutes
  apart (it was cut off from Redis, or suspended) clears every kind, since an
  entry may have been trimmed unread. An entry a server cannot parse (a kind
  it does not know) clears every kind too. Writers' clocks are assumed to be
  within minutes of each other, as the half of the retention left over.
- **Many entries.** One poll takes at most 2,000 entries and reads on at once
  if there are more, so a burst does not wait a tick per batch.

A poll's cost follows the write rate, not the number of sites: the hash holds
one field per kind (19), and the stream is read from an id.

### Choosing it: what was measured

Redis commands against a local Redis 7, on a busy shared machine, so read the
ratios, not the microseconds:

| Candidate | Read path | Poll, 1,000 sites | Poll, 10,000 sites |
|---|---|---|---|
| Counter per `(kind, site)` in the hash `cache:gen` | one in process map lookup per read, beside the entry | `HGETALL` of 1,000 fields: 0.56 ms avg, 14.8 KB | 4.6 ms avg, 168 KB |
| **Stream of `(kind, site)` bumps** (chosen) | none: the entry carries its site | `XRANGE` of 50 entries: 0.25 ms avg; with nothing new, 0.12 ms | the same: it does not depend on the number of sites |
| Entry stamped with its site's generation | one sharded map read per cache read | as the counters, or as the stream if the generations arrive by it | |
| Dropping a site's entries by key, driven by the stream | none | as the stream | |

The counters grow the poll with the number of sites (the 10,000 field
`HGETALL` the design ruled out). Stamping every entry with a generation puts a
map read on every cache hit; its read cost was not timed here, because the
stream plus a clear by site removes the need. The read path timings are not
measured in this change (see "What was not measured").

The clear by site was moka's `invalidate_entries_if` at first. That registers a
condition which reads check until one background scan has gone over the cache. An
entry whose write was on its way when the scan ran escaped both and was served
until its time limit: with four other threads on the cache, up to 1 clear in 100
left its entry. `clippy.toml` refuses that method now. A load that read
the old row before the write and stores it after the clear is still not caught (see
"Invalidation guarantee").

### What is converted

`CacheKind::Items` (`ItemService::invalidate`, when the item's site is known:
the cached entry's site, else the request's) and `CacheKind::Permissions`
(`site_roles`: `add_role`, `remove_permissions`, `add_member`,
`remove_member`). A write on a server that neither holds the item nor runs in
a site's request, a command or a job with no site, still bumps the whole kind.

Later parts, each a conversion of one kind and its writers, none changing the
mechanism:

1. **Gather.** `GatherService::refresh_local` reloads every site's query
   definitions from Postgres; the per site version reloads one site's. Its
   `distinct_values_cache` is keyed by the site and by the type, the field and
   the access rule its options were read under.
2. **Categories, Menus, Redirects, FieldAccess, SiteConfig, Lenses,
   GroupTypes, SitePlugins, Themes, TextFormats, Locale, Languages, Users.**
   Each cache needs the site in its key or entries, then its writers pass the
   site.
3. **`PermissionService::invalidate_user`** drops a user's entries on every
   site (a role change on the network): left whole, since a user's roles span
   sites.
4. **Writes through a plugin's `db` host functions** (`clear_then_bump`, by
   table name) cannot name a site and clear the whole kind.
5. **`stage` and `search` item bumps** (stage moves, search reindex) clear the
   whole item kind.

### Groups

A group is a room inside a site: grouped content, memberships and group
types belong to the site. With per site invalidation alone a write in one
group of a site drops that site's cached items, so a site with many groups
sees the neighbour problem again at the group level. Per group invalidation
would need an item's group at invalidation time (a join, or the group stored in
the entry) and a second dimension on the stream entry. It was **planned, not
built**: it needs the item cache's entry to carry its groups, which changes
every insert site, and a hot path cost this change must not take without a
number. The recommendation is to build it only if the one site, 100 groups
measurement (item hit rate with writes spread over the groups) shows a hit rate
well below the per site one; the numbers were not taken here (no database), so
this stays a numbered later part: **Part G1**, add the group to the stream
entry and the entry's key, clear by `(site, group)`.

### Shared caps

`RedirectCache` holds 10,000 entries for the whole install; one site's churn
evicts another's. Its fix is a per site share or weighted eviction, and the
measurement is one site redirecting hard while another's hit rate is read.
**Part C1**, not done here. The same applies to every cache with one install
wide `MAX_CAPACITY` (items, permissions, field access, categories): their
neighbour effect is capacity, not invalidation, and is measured the same way.

### What was not measured

This change was built where no Postgres was available. The generation tests
that need only Redis ran (`cache_test`: the three `per_site` and `one_site`
tests, and the existing ones for owed bumps, baseline, reset and epoch). The
benchmark (`measure_a_thousand_sites`, before and after), the single site
bench (`scripts/bench.sh`), the groups hit rate and the shared cap numbers
were not run, and so are not in this page.

### Losing stream entries, and the limits that follow

The stream and the hash are separate Redis keys, so the stream can be lost
while the hash, the epoch and the Redis identity are unchanged (the stream key
evicted, or evicted and made again by a later write), and a server that falls
more than the retention behind has entries trimmed unread. Every write of an
entry therefore also increments `_scoped_seq` in the hash, in the same
transaction. A poll reads the count and the entries after the server's
position in one transaction, and the entries it takes must equal the count
added since that position (a read that stopped at a full batch need only be
fewer). A shortfall is a loss: the server clears every kind, as after a Redis
reset. An unread stream key and a trimmed prefix both show this way.

Limits that keep the work bounded:

- **Many sites in one poll.** A site's clear reads the whole cache once: about
  8 ms for a full item cache of 50,000 entries when it drops 500 of them, 32 ms
  when it drops all of them (an install with one site), and under 1 ms for 10,000
  entries. A poll that names more than 32 sites of one kind clears
  the whole kind instead (`SCOPED_COLLAPSE`), which reads nothing. So
  a full item cache and 32 sites written in one poll take up to a quarter of a
  second more, in steps that let other work run.
- **Owed bumps.** After an outage a poll sends at most 500 owed per site
  bumps; more are sent as whole kind bumps, so the recovery transaction stays
  small.
- **A Redis that refuses the stream commands** (an ACL). The poll drops the
  stream reads after logging once, and a writer whose transaction is refused
  bumps the kind whole, so every server still clears on the counter.

During a rolling upgrade a server that predates this change reads only the
hash and does not see a per site bump, so it serves an item or a site's
permission entry until its time to live runs out. The Items and Permissions
caches bound that by their expiry; a rollout that cannot accept it bumps the
affected kinds whole once the last old server is gone.

Items and Permissions are the converted kinds; every other kind, including
Gather, still bumps and clears whole, as the later parts above list.
