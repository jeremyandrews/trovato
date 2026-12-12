# B575e: why the deep reply read four users against three

## The symptom

`comment_thread_settings_test::a_deep_reply_names_its_parent_without_another_user_read`
(`crates/kernel/tests/comment_thread_settings_test.rs`) failed now and then in
full runs, in CI Test shards 1, 2 and 3, Coverage shards 1 and 3, and in local
`cargo test --all` runs, always the same way:

```
assertion `left == right` failed: the deep reply's page reads no user the first page does not
  left: 4
 right: 3
```

It never failed alone. The test clears the process's user cache, loads the
first page of a one comment a page thread and counts its statements that read
the `users` table, then does the same for page 5, the depth 4 reply, and
requires the two counts to be equal: the deep reply names its parent's author
only when the parent is on the same page, so it reads no user the first page
does not.

## Which read was the fourth

A tracing layer recording a backtrace for every statement that read `users`
(a throwaway change, not committed) named every read. On a cold cache both
pages make the same four:

1. `routes::helpers::get_user_context`: the signed-in viewer, read straight
   from the table (`User::find_by_id`, no cache).
2. `UserService::author_views` from `routes::item::view_item`: the item's
   author, for "by {{ author.name }}", through the user cache.
3. `UserService::find_by_id` from `routes::comment::render_thread`: the author
   of the comment on the page (the first member on both pages), through the
   cache.
4. `UserService::find_by_id` from `middleware::query_profiler::shows_detail`:
   the viewer again, through the cache, to decide the Server-Timing detail.

Alone, both pages read 4 and the test passes. In the failing run captured
with backtraces the deep page read those 4 and the first page read only 1, 3
and 4: its item author lookup (2) was a cache hit, although the test had just
cleared the cache. (The instrumented runs failed in 3 of their first 4, the
backtraces slowing the requests enough to widen the window.)

## The cause

The item's author was the anonymous account, `Uuid::nil()`, as is every other
item the tests in this binary create (the file's `item` helper writes them
that way). The user cache (`UserService`'s `moka` cache) is one per
`AppState`, and every test in the binary shares one state (`shared_app()`),
so it is shared by every test the binary runs at the same time. Between the test's
`clear_local()` and its measured request, another test rendering one of its
own items called `author_views(&[Uuid::nil()])` and put the anonymous account
back into the cache. The measured page then found its author there and read
one user fewer. Whether that happened before the first page, the deep page,
both or neither was a matter of thread timing, so the comparison failed only
when exactly one of the two pages got the free read. More threads busy at
once (CI runners, the Coverage build, a loaded machine) made it likelier.

It is not a product bug: each page reads the users it needs, and a lookup
another request made a moment earlier being reused is the cache working. Only
the measurement assumed the cache was the test's own.

The other candidates were ruled out by the same capture:

- A process wide counter bumped by another test: the count comes from a
  subscriber scoped to the measured request's future
  (`WithSubscriber::with_subscriber`), so another test's statements are never
  counted. Every counted statement's backtrace was the measured request's.
- A user cache clear partway through the page (another test's write bumps
  `CacheKind::Users` and the generation watcher clears the cache within
  250 ms): that could only add a read if the page looked up one id twice
  through the cache. The viewer's two reads are one uncached and one cached,
  and the item author was not otherwise read on the page, so it could not;
  and the failing pages had one read fewer, not more.
- A background task: no counted read came from outside the request.

## The proof

`a_neighbours_user_lookup_leaves_the_count_alone`, added red first
(commit f1b60cda0), measures each page of the same fixture twice, once as the
original test does and once with a neighbour's lookup of the anonymous account
(`app.state.users().find_by_id(Uuid::nil())`) run between the clear and the
page, exactly what a concurrent test's item page does. It failed every time,
5 of 5 alone:

```
assertion `left == right` failed: /item/…: a neighbour's lookup moved the count
  left: 3
 right: 4
```

## The fix

The measured item is now written by an account the test creates (`owner` in
`deep_thread`), whom no other test reads. No neighbour can load that page's
author into the cache, and since the author is not the viewer or the comment's
author, no id is read through the cache twice in one page, so a clear arriving
partway through cannot change the count either. The forcing test passes, and
with the fix reverted (the item's author set back to `Uuid::nil()`) it fails
again, 3 against 4.

The assertion is unchanged: the deep reply's page must read exactly as many
users as the first page. A reply that looked up its parent's author on an
earlier page would still add a read and fail it.

## Other tests

No other integration test clears the user cache and counts user reads, so
there was nothing to share a helper with. `server_timing_test` clears the
user cache to see a blocked account, and counts no reads.
