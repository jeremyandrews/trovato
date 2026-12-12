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

3. **The CI timings fit.** A passing run takes the sync, `SETTLE` (1 s) to
   drain, the wait for the owed bump, and `SETTLE` again: just over 2 s. The
   failures took 2.187 s and 2.235 s, so the sync and the wait for the owed
   bump took about 0.2 s together. The other tests of the target, run beside
   it, were quick (0.005 s, 1.004 s, 1.256 s), so the runner was not stalled.
   That rules out a cause that needs a long delay (the second one below) for
   those runs, and fits a race of a millisecond.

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

Every test that uses `RedisCut` goes through the same `set_down`:

- `a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect`
  (cuts with a relay open: this flake);
- `a_watcher_that_starts_while_redis_is_unreachable_clears_on_its_first_read`
  (cuts before any connection, so it could not race, and now awaits the cut);
- the two forcing tests.

## A second hole, found on the way: the sync could finish before the bump landed

Candidate 2 of the brief was "a bump from the sync loop is still in flight
when `drain_after_settle` returns". It was real, though not what failed in CI.
The other server's watcher started with no baseline, and a watcher's first
read without a baseline clears every kind, items included. The sync loop
bumped once and waited for a clear of items, so that first read could end the
sync before the writer's bump had reached Redis. If the bump then landed late
in the second `drain_after_settle` waits, the other server cleared for it
after the drain, inside the window the test asserts is quiet: the same
message. It needs the writer's first bump to take most of a second (its
connection is the first through the proxy), which the CI timings above do not
show, so it is a latent cause, not the observed one.

**Forcing test.** `servers_are_in_step_only_once_the_writers_bump_has_landed`
starts the proxy with `CutTiming { connect_delay: 2 * SETTLE }`, so the
writer's bump lands two seconds late, and runs the sync, now the helper
`watch_in_step` that the main test calls. Against the old sync it fails every
time:

```
assertion `left == right` failed: the servers were taken to be in step before the writer's bump reached Redis
  left: None
 right: Some(1)
```

**The fix.** `watch_in_step` calls `take_baseline` on the other server before
it starts its watcher, as a server does at startup, so its only clear of
items is the one for the writer's bump, and it sends one bump instead of up to
ten, so none is still on its way when that clear arrives.

## The third candidate, ruled out

Candidate 3 was a clear for a reason other than a new bump: a reconnect, a
poll error, or an initial read. The other server reads Redis directly, not
through the proxy, so the cut never touches its connection. A failed poll
`continue`s without clearing anything. A reset clears every kind only when the
epoch or the Redis `run_id` or `master_replid` changes, and none of them
changes in a test. The initial read is the second hole above, now closed by
the baseline.

## Revert check

With the fix commit reverted (the file as of the red commit), both forcing
tests fail as quoted above; with it, both pass, and so does the whole target.

## What the forcing tests cost

A first version waited a second in the cut test and three in the sync test,
and doubled the target's time: the weights drift gate measured it at 17.2 s
against its weight of 6.1. Raising the weight moved targets between shards,
and in the new partition `admin_i18n_test` (shard 3) failed on log text
another target had left behind, a shard order dependency outside this change.
The forcing tests now use 250 ms and two seconds, which still fail every time
against the old code (5 of 5 each), and the target is back to about 3 s, so
the weight and the partition are unchanged.
