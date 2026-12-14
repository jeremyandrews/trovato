# B575j: why the last of 1,000 sites ran one statement more

## The symptom

`tenant_isolation_test::a_thousand_sites_cost_no_statement_per_request`
(`crates/kernel/tests/tenant_isolation_test.rs`) failed twice in CI, both times
in Test shard 2 and both times in the shard's second pass over the same
database, never the first:

| Run | Commit | First pass | Second pass |
| --- | --- | --- | --- |
| 48938797123 attempt 1, job 150518479246 | BG52b's branch, `188ba7f18` | ok, 6.9 s | FAILED, 7.8 s |
| 48962229867 attempt 1, job 150593838837 | main, BG54a merge `e046af7e` | ok, 5.0 s | FAILED, 7.0 s |

Both printed the same line before the assertion:

```
BG4j scale: statements per warm anonymous request: item page 14 single site, 14 on the first of 1000 sites, 15 on the last; front page 10 single site, 9 on a site
assertion `left == right` failed: the statements do not grow with the number of sites
  left: 15
 right: 14
```

The test seeds 1,000 sites and compares the statements of a warm anonymous
item page on a single site, on the first site and on the last.
`warm_statements` reads the page once to warm it, then takes 20 profiled
samples and keeps the count most of them ran, so one stray statement cannot
fail it: the extra statement ran on more of the last site's samples than any
other count did. The message printed counts only.

The statements a sample counts are the request's own: the profile is task
local (`telemetry::profile`), so a background poll or another test's query
never lands in it. The extra statement was work the measured request did,
because a cache it reads was empty.

## What can add one statement to a warm request

A throwaway probe (not committed) warmed a site's item page on the scale
test's host mode app, then for each cache kind bumped its generation, waited
for the watcher (`cache::generation::SETTLE`) and read the page twice. Five
kinds add statements to the next request and none to the one after:

| Kind cleared | The statement the next request adds |
| --- | --- |
| `Permissions` | the anonymous role's permissions (`roles` join `role_permissions`) |
| `Users` | `select * from users where id = $?` |
| `Items` | the item row |
| `Menus` | `select ... from menu_link where stage_id = $? and tenant_id = ?::uuid ...` |
| `SiteConfig` | `select value from site_config where key = $? and tenant_id = $?` |

Every other kind adds nothing to this page by being cleared. One more
statement comes from data rather than a cache: while a network group type
holds the page's item type, the page reads that item's group facts
(`select gc.target_id as item_id, ... from group_relationship ...`), found when
the first version of the fix ran the measurement in a process of its own
(below).

## What the samples saw

A throwaway instrumented copy of the test (not committed) logged every
sample's time and, for each sample whose count was not the most common, the
statements it ran on top. Two full runs of the target, four test threads as CI
runs it, on a loaded Mac Studio:

- Samples took 30 to 500 ms; the last site's mostly 100 to 270 ms, the first
  site's 30 to 120 ms.
- Run 1: the single site's item page read `menu_link` alone on sample 7, and
  on sample 6 everything at once (permissions, item, user, site_config and
  `menu_link`).
- Run 2: the single site's item page read `menu_link` alone on samples 8, 9,
  10 and 13, and with the user on 14; its front page read `menu_link` on
  samples 16, 17 and 18. Five of twenty samples of one page, in a burst.

Both runs passed, because the bursts fell on the single site's pages, whose
count the test does not compare across sites, and covered fewer than half of
the samples. A burst that covers most of the last site's twenty samples is
exactly the failure.

## The cause

The measurement shared its process, its Redis and its fixture item type with
the 75 other tests of the binary, which run four at a time beside it and write
all the time. Any of three things they do makes the measured page run one
statement more for as long as it lasts:

1. **The config menu cache is one per process.** `CONFIG_MENUS` in
   `crates/kernel/src/menu/navigation.rs` is a `static`, shared by every app a
   test binary builds. Every item update, item delete, item translation, URL
   alias write and menu link write calls `invalidate_config_menus()`
   (`models/item.rs`, `content/item_service.rs`, `models/url_alias.rs`,
   `models/menu_link.rs` and others), which empties it at once, with no
   throttle. Every item page reads it for its navigation, so each such write
   by a neighbour makes the measured app's next request read `menu_link`
   again. The neighbours write in bursts (a test seeding posts, a cleanup):
   run 2 above.
2. **The cache generations are one Redis hash.** The same writes, and every
   other write of the other tests, bump `cache:gen` in the Redis the measured
   apps also poll every 250 ms; each poll that saw a bump clears that kind in
   the measured apps too: the whole-kind waves above.
3. **The fixture item type is shared, and the group tests govern it.** The
   scale test's posts were of `ITEM_TYPE`, the file's fixture type. The group
   tests of this file (BG4k) save a public *network* group type holding that
   type and remove it when they end, seconds later. While one exists, every
   site's item page of that type reads its group facts
   (`GroupRules::facts`, `select gc.target_id as item_id, g.type as
   group_type ... from group_relationship ...`): one statement, on every
   request, for the whole life of that test. The measured apps hear of the
   type through the `GroupTypes` generation and reload.

Each is exactly one statement on the measured page, the 15 against 14, and
each can last through most of one site's twenty samples (the group type for
seconds; a write burst through samples of 100 ms or more on a CI runner)
while missing the other site's. The third fits the CI signature most closely
(a single persistent statement on the last site, the single site and the
first site equal), but the failure printed counts only, so which of the three
CI hit is not known; the fix removes all three.

None is a product bug: a write must clear the menus, a bump must reach every
server, and a group type over a content type governs its pages. What was
wrong was the measurement: it compared warm requests while other tests were
allowed to change what those requests run. Which site's samples that landed
on was thread timing, so the test failed now and then, and more on a busy
runner. Both failures came in a second pass; that pass runs prebuilt and so
interleaves the tests differently, but nothing here needs a second pass, and
the forcing test below fails without one.

## The proof

`a_neighbours_cache_clears_never_reach_the_thousand_sites_measurement` runs
the same measurement with two neighbours in the process the other tests run
in, for as long as it runs: one calls `invalidate_config_menus()` every 25 ms
(what an item update does; more often than a sample takes, so a clear that
reaches the measurement lands in every sample), the other holds a public
network group type over the fixture item type (what the BG4k tests do). Every
sample of every warm page must have read its menus from the cache, and every
sample of a page showing only the measurement's own posts must have read no
group facts: each of the twenty, not only the count most of them ran, so a
clear that reaches a few samples fails it as well as one that reaches most. (The
single site's front page lists every promoted item of the single site, the
other tests' included, so whether it reads group facts is theirs to decide.)

It was committed red twice (then checking the most common count's sample of
each page, and clearing every 5 ms). With only the menu neighbour and the measurement
still in the binary's process (`f91f35e66`):

```
test a_neighbours_cache_clears_never_reach_the_thousand_sites_measurement ... FAILED
the warm single site item page read its menus again, so a neighbour's cache clear reached the measurement: [
```

With the measurement in its own process but its posts still of the fixture
type, and the group neighbour added (`397de3976`):

```
test a_neighbours_cache_clears_never_reach_the_thousand_sites_measurement ... FAILED
the warm single site item page read group facts, so a neighbour's group type reached the measurement: [
```

With the fix it passes. In the process measuring alone the generation watcher
polls every 10 ms, so a bump that reached the measured apps would show on
every sample; none does.

Each part of the fix is needed on its own. With only the measuring process's
private Redis taken out (it measures on the shared one, everything else kept),
the forcing test failed in 3 of 3 runs, and the thousand sites test beside it
failed in 2 of them, naming the statement:

```
assertion `left == right` failed: the statements do not grow with the number of sites: ...
only on the last: []; only on the first: [
    "select id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed from menu_link where stage_id = $? and tenant_id = ?::uuid order by menu_name asc, weight asc, title asc",
]
  left: 11
 right: 12
```

The neighbour's `Menus` bumps reached the measured apps through the shared
generation hash and cleared their menus on some samples of one site and not
the other's: the CI failure, with its statement named.

## The fix

`scale_measurement` runs the measurement in a process of its own: the test
starts its own binary again for itself alone (`--exact`, one test thread,
named under the bundle's module in a CI shard bundle), passes when that
process passes, and prints that process's output either way, so a failure
still shows both statement lists and their difference.

- No neighbour shares its process, so no in-process clear reaches it.
- The measured apps use a Redis database of their own (14, 15 for the
  forcing test and 11 for the benchmark, which can each run at the same time
  as the others; not the generation tests' 12 nor the performance tests' 13),
  emptied before it starts and after it ends, so no other test's generation
  bump reaches them. `scripts/test-all.sh`, whose lane k uses database k,
  refuses more than 10 lanes, so no lane shares one of these. (The measuring process's
  watcher can write the generation hash's epoch back in the moment before the
  process exits; the next run empties the database first.)
- Its posts are of an item type of its own, `bg4j_scale_<random>`, made per
  measuring process and removed after its posts, so no group type of another
  test holds them. This also keeps the measuring process from removing the
  shared fixture type: the file counts that type's users per process, and the
  measuring process, counting only itself, would delete it under the others.
- The test sets up the binary's shared app (`host_app`) before it starts the
  measuring process. On a fresh database that app enables its plugins
  (comments, categories, audit log) as it starts; a measuring process started
  meanwhile read the plugins half enabled, kept that for its whole run on a
  Redis that never heard the rest, and its single site item page ran two
  statements the sites' did not (the item type and a comment thread). Run
  with the forcing test on a fresh database, the thousand sites test failed
  in 3 of 3 runs that way; set up first, it passed in 3 of 3. On a database
  another target had set up already, as in CI, it never showed.
- The forcing test checks every sample of every page, not only the one the
  most common count ran, and the measuring process says it finished by
  printing a line of its own after its check, which the test looks for,
  rather than relying on libtest's summary.

A fresh scratch database for the measuring process was tried and rejected:
migrating one took 31.7 s on the Mac Studio (169 kernel and 35 plugin
migrations), and CI's performance tests, which do that, take 20 to 26 s a
test, so it would break the 30 s per test budget.

Nothing is serialised: the other tests keep running beside it, and the
measurement keeps its 20 samples and its most common count. The assertion that
the last site runs the first site's count is unchanged, and on failure now
prints both statement lists and what each ran that the other did not.

## A product bug found on the way: 64 sites' menus

While ruling out the per site cache candidates, the hunt found one cache on
this page sized below 1,000 sites: `CONFIG_MENUS` held 64 entries, keyed
`(site, stage, language)`. Every other per site cache the page reads is far
larger (permissions and users 10,000, items 50,000, the front page path and
the content type registry's site types 100,000).

`moka` admits a new entry to a full cache only if its key has been read more
often than the entry it would evict. With 64 busy sites cached, a newly read
site's menus were refused on every insert, so every request on it read
`menu_link` again. On a hosted network with more than 64 active sites that is
the statement per request per site the thousand sites test exists to forbid.
Two unit tests in `crates/kernel/src/menu/navigation.rs`, on a cache built as
`CONFIG_MENUS` is, were committed red and pass with the fix:

- `a_site_first_read_after_busier_sites_keeps_its_menus_cached`: eighty sites
  read thirty times each, then a new site read 21 times, as the thousand sites
  test reads one. With 64 entries the new site's menus were loaded on **21 of
  21** reads.
- `the_menu_cache_holds_every_site_of_a_thousand_site_network`: 1,000 sites
  inserted once. With 64 entries, **936 of 1,000** lost theirs.

| Busy sites, read 30 times each | New site's loads in 21 reads, 64 entries | With the new bound |
| --- | --- | --- |
| 32, 48, 60 | 1 | 1 |
| 64 | **21** | 1 |
| 80 | **21** | 1 |
| 200 | 2 | 1 |

The cache is now bounded by what it holds rather than by how many sites:
`CONFIG_MENUS_CAPACITY`, 500,000 units of `config_menus_weight` (one per
entry, link and alias). That is every site of a 100,000 site network with a
few links each, or 1,000 sites with 500 each, and at a few hundred bytes a
link some 150 MB at most; a few sites with very large menus cannot grow it
past that (`the_menu_cache_is_bounded_by_what_its_menus_hold`). Below its
capacity `moka` admits every entry, and only sites read within the TTL (300 s)
hold one.

It is not shown to be what CI hit: an instrumented local run of the whole
target read menus for 40 distinct sites, so the cache never filled there. It
gives the same extra statement, though, in any process that reads more than
64 sites, a test binary included, and it is fixed here for that reason.

## What this leaves

A menu write anywhere still clears every site's cached menus, in its process
at once and on other servers through the `Menus` generation. That costs one
`menu_link` read per site after each such write, not one per request. Keying
that invalidation per site is a separate change.
