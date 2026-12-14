# B575i: why the Redis reconnect cache test failed

The test is
`cache_test::a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect`
(`crates/kernel/tests/cache_test.rs`). A writer `Generations` reaches Redis
through `RedisCut`, a TCP proxy in the test; a second `Generations`, the other
server, reads Redis directly. The test brings the two in step, cuts the proxy,
bumps on the writer, waits until the writer owes the bump, waits `SETTLE`,
and asserts that the other server cleared nothing. In CI it sometimes failed
there:

```
the other server cleared something while the writer was cut off
```

Seen in run 48750997898 (Test shard 3, 2.187 s), in `main` run 48901032765
(Coverage shard 3, 2.235 s), on B382b's Coverage shard 2 and on BG15b's Test
shard 4.

## The cause: the cut was not a cut when `set_down` returned

`RedisCut::set_down(true)` set a `watch` channel and returned. Each proxied
connection was a task running

```rust
tokio::select! {
    _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
    _ = cut.wait_for(|down| *down) => {}
}
```

so the cut took effect only when the runtime next polled that task, and
`select!` polls its branches in a random order. The test bumps right after
`set_down` returns. When the relay's task ran late enough that the bump's
bytes were already waiting on its inbound socket, one poll could find both
branches ready. If it polled the copy first, it read the bump (a `MULTI`,
`HINCRBY`, `EXEC` pipeline) and wrote it to Redis, then polled the cut and
ended, dropping both sockets before Redis's reply came back. Redis counted the
bump; the writer saw its connection close, got an error and recorded the bump
as owed. The other server's next poll saw the counter move and cleared items:
the failure, with the writer still "cut off".

Nothing in `trovato_kernel::cache::generation` is wrong here. A bump whose
request reached Redis and whose reply was lost cannot be told from one that
never arrived, so the writer owes it and sends it again; the second clear is
an extra clear, never a missed one. That is the at least once delivery the
module documents. The test's premise, that nothing the writer sends after the
cut reaches Redis, was what failed: the proxy did not guarantee it.

### Proof

1. **The window is a scheduling delay of about a millisecond.** In the first
   draft of the forcing knob below, the relay's cut branch ran
   `tokio::time::sleep(notice_lag)` even when the lag was zero, and a zero
   sleep still waits for the timer's next tick, about a millisecond, while the
   relay keeps copying. With nothing else changed, the main test then failed
   in **14 of 20** runs alone on the Mac Studio: 9 with the CI message, "the
   other server cleared something while the writer was cut off" (the bump
   reached Redis and its reply was dropped), and 5 with "did not fail into an
   owed bump" (the reply got through as well, so nothing was owed). Without
   that tick it passed 20 of 20 alone and 400 of 400 in a storm of 24 parallel
   copies under load. A relay that runs a millisecond late is all it takes,
   and a four core CI runner gets there now and then.
2. **A forcing test.** `nothing_reaches_redis_through_a_cut_once_set_down_returns`
   starts the proxy with `CutTiming { notice_lag: 250 ms }`, a relay that
   notices the cut a quarter second late and relays all the while, as a busy runtime
   would run it. It bumps once through the proxy, cuts it, bumps again, and
   asserts that the counter in Redis stays at 1 until the writer owes the
   bump. Against the old proxy it fails every time:

   ```
   assertion `left == right` failed: a bump sent after set_down returned reached Redis through the cut
     left: Some(2)
    right: Some(1)
   ```

3. **The CI timings fit, but do not decide.** A passing run takes the sync,
   `SETTLE` (1 s) to drain, the wait for the owed bump, and `SETTLE` again:
   just over 2 s. The failures took 2.187 s and 2.235 s, and the other tests
   of the target, run beside them, were quick (0.005 s, 1.004 s, 1.256 s).
   That fits a race of a millisecond, but the second cause below fits the
   same totals: its late bump would travel during the drain, which the total
   counts anyway. The CI logs hold nothing that dates the bump, so they do
   not say which of the two failed there. The first is the one a millisecond
   of lateness sets off (14 of 20 above); the second needs the writer's
   first bump to take most of a second. Both are fixed.

### The fix

`RedisCut` keeps the `JoinHandle` of every relay. The accept loop checks
`down` and registers a new relay under one lock, and `set_down(true)` sets
`down` and takes the relays under the same lock, then awaits each one. A relay
is `select!` with `biased;`, the cut first, so once its task has noticed the
cut it passes on nothing more. `set_down` is now `async` and returns only when
every relay has ended and dropped both its sockets: whatever the writer sends
after that has nowhere to go. A connection still in the listener's backlog is
accepted after the flag is set and dropped unread.

The relays still notice the cut themselves, so with `notice_lag` the cut takes
that long to return, and the forcing test passes because nothing is sent until
it has. The assertion of the main test is unchanged.

Every test that cuts a `RedisCut` goes through the same `set_down`:

- `a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect`
  (cuts with a relay open: this flake);
- `a_watcher_that_starts_while_redis_is_unreachable_clears_on_its_first_read`
  (cuts before any connection, so it could not race, and now awaits the cut);
- `a_bump_for_one_blog_that_fails_is_owed_and_arrives` (BG62b's per blog
  bump, the same shape as this flake: it cuts with a relay open and asserts
  the other server saw nothing);
- `nothing_reaches_redis_through_a_cut_once_set_down_returns`, the forcing
  test above;
- `a_sync_whose_baseline_failed_does_not_return_early`, below.

The forcing test reads the counter once more after the writer owes the bump.
A bump relayed to Redis whose reply was dropped also leaves the writer owing
it, and Redis may count it after the read inside the loop; the last read
catches that case, the one CI saw. It is one read later, not an ordering
guarantee: proving that Redis has drained the dropped connection would need
its client list.

## A second hole, found on the way: the sync could finish before the bump landed

Candidate 2 of the brief was "a bump from the sync loop is still in flight
when `drain_after_settle` returns". It was real.
The other server's watcher started with no baseline, and a watcher's first
read without a baseline clears every kind, items included. The sync loop
bumped once and waited for a clear of items, so that first read could end the
sync before the writer's bump had reached Redis. If the bump then landed late
in the second `drain_after_settle` waits, the other server cleared for it
after the drain, inside the window the test asserts is quiet: the same
message. It needs the writer's first bump to take most of a second (its
connection is the first through the proxy). The CI logs cannot rule that out
(see the timings above), though a millisecond of lateness is far more often
on hand than most of a second.

**The fix.** `watch_in_step` calls `take_baseline` on the other server before
it starts its watcher, as a server does at startup, so its only clear of
items is the one for the writer's bump, and it sends one bump instead of up to
ten, so none is still on its way when that clear arrives.

A baseline that cannot be read is not an error: `take_baseline` logs and
leaves none, and the watcher's first read then clears every kind, which would
open the same hole. So `watch_in_step` also reads the counter after the clear
and fails unless the bump has landed.

**Forcing test.** `a_sync_whose_baseline_failed_does_not_return_early` starts
the writer's proxy with `CutTiming { connect_delay: 2 * SETTLE }`, so its bump
lands two seconds late, and cuts the other server's own proxy while it takes
its baseline, restoring it 300 ms later: the other server's watcher then
starts without a baseline, as it always did before this change. The sync,
the helper `watch_in_step` that the main test calls, must panic with "the
other server cleared before the writer's bump reached Redis". The old sync
(no baseline, no check) returned in 1.5 s with the bump still on its way, and
so did the new one without the check; both times the test failed:

```
test a_sync_whose_baseline_failed_does_not_return_early - should panic ... FAILED
note: test did not panic as expected
```

A first version of this proof was a separate test,
`servers_are_in_step_only_once_the_writers_bump_has_landed`, that ran the
sync with a good baseline and asserted the counter had landed; it failed the
same way against the old sync. With the check inside `watch_in_step` it
proved nothing the test above does not, and its two second delay pushed the
target past its weight, so it was folded into this one.

## The third candidate, ruled out

Candidate 3 was a clear for a reason other than a new bump: a reconnect, a
poll error, or an initial read. The other server reads Redis directly, not
through the proxy, so the cut never touches its connection. A failed poll
`continue`s without clearing anything. A reset clears every kind only when the
epoch or the Redis `run_id` or `master_replid` changes, and none of them
changes in a test. The initial read is the second hole above, now closed by
the baseline.

## Revert check

With the fix reverted, both forcing tests fail as quoted above; with it, both
pass, and so does the whole target.

## How firm the forcing tests are

The fixed code passes these tests by what it guarantees, not by timing:
once `set_down` has returned no relay is left, and the sync with a baseline
cannot see a clear of items before the bump lands. Their failure against the
old code rests on margins, not an enforced order: the cut test needs the
second bump to reach the relay within the 250 ms the relay takes to notice
(a bump crosses it in well under a millisecond), and the sync test needs the
other server's first read within about a second of the start, against a bump
held back two. A runner stalled past those margins would let the old code pass
them, a false green on reverted code, never a false red on the fix. An
enforced order would need the relay to wait on the test, and then the fixed
`set_down`, which waits for every relay, would wait on the test too.

## What the forcing tests cost

A first version waited a second in the cut test and three in the sync test,
and doubled the target's time: the weights drift gate measured it at 17.2 s
against its weight of 6.1. Raising the weight moved targets between shards,
and in the new partition `admin_i18n_test` (shard 3) failed on log text
another target had left behind, a shard order dependency outside this change.
The forcing tests now use 250 ms and two seconds, which still fail every time
against the old code (5 of 5 each), and the target is back to about 3 s, so
the weight and the partition are unchanged. BG62b later added per blog tests
to the same target (its longest four seconds); with them, the separate sync
test pushed the target past twice its weight once more (17.0 s), and folding
it into the failed baseline test, as above, brought it back.

## A neighbour that shared its hash across processes

`a_hash_emptied_and_bumped_back_to_the_seen_value_clears_the_other_server`
worked on the fixed hash `cache:gen` in the generation tests' Redis database,
and deleted it at its start and end. Two processes of the binary at once (two
local shard lanes, or the flake gate's two lanes, which runs every test of a
file whose helpers changed) emptied each other's counters: the flake gate on
this branch failed with "Response type not convertible to numeric (response
was nil)" where the test reads back the counter it had just synced. Two
copies of the test started 0.2 to 1.6 s apart failed 17 times in 40
processes. It now uses a hash of its own, `cache:gen:test:<uuid>`, and
deletes that hash and its `:scoped` stream; its steps and its assertion are
unchanged, and the same 40 processes all passed, as did the flake gate run
locally (17 tests, 20 runs, both lanes), with the failing seed too.
