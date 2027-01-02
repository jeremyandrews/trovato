# TP13: where one fill slice spends its time

One slice of the fill, run by hand as `EXPLAIN (ANALYZE, BUFFERS, WAL, VERBOSE)`
inside a transaction that is rolled back (`explain/`, written by the script
below). The database is a copy of the 100,000 item site the before build
generated (`trovato generate --items 100000 --seed 1`), whose 100,000 `blog`
items have no copy yet, as the first serve finds them. The statement is the
one `fill_locked` sends, for slice `7f` and slice `80` of the `blog` type,
whose one marked field is `field_tags`. `item` carries 45 indexes.

The 1,000,000 item site was not generated in this run (see `RESULTS.md`), so
this breakdown is at 100,000 items: a slice holds 390 to 424 items there, and
about ten times as many at a million. Every cost below is per row, so the
proportions hold.

The pod was not idle while these ran (a clippy and doc build shared the
8 vCPUs), so read the proportions, not the milliseconds.

| Run | Slice | Rows | Total | Update node | Queue trigger | WAL records | WAL bytes |
|---|---|---|---|---|---|---|---|
| before, cold cache | 7f | 424 | 1,193 ms | 932 ms | 255 ms, 424 calls | 10,614 | 1.7 MB |
| before, cold cache | 80 | 390 | 1,000 ms | 703 ms | 294 ms, 390 calls | 9,759 | 1.5 MB |
| before, warm | 7f | 424 | 538 ms | 350 ms | 186 ms, 424 calls | 10,581 | 1.6 MB |
| before, warm | 80 | 390 | 468 ms | 267 ms | 137 ms, 390 calls | 9,815 | 5.0 MB (673 full page images) |
| after (new migration), warm | 7f | 424 | 471 ms | 401 ms | not called | 10,606 | 21.1 MB (3,787 full page images) |
| after (new migration), warm | 80 | 390 | 445 ms | 440 ms | not called | 9,821 | 11.2 MB (1,834 full page images) |

The "Update node" time is the statement's own work: it includes reading the
rows (an index scan of `item_pkey`, 5 to 60 ms warm) and writing each new row
version with an entry in every index. The queue trigger's time is reported
by PostgreSQL apart from it. WAL bytes swing with how many pages get their
first change after a checkpoint (full page images); the record count does not,
and it is the same before and after: about 25 records a row, one for the heap
and one for each index the new row version enters.

## What it shows, in order of size

1. **Writing the row and its 45 index entries**, 60 to 70 percent of a
   slice before the change and all of it after: `filter_values` feeds
   expression indexes, so the update is never HOT and every index on `item`
   gets a new entry for every filled row. This is the cost of writing the
   copy at all; neither the slice size nor skipping unchanged rows touches it
   (the statement already skips a row whose copy is right: `IS DISTINCT FROM`).
2. **The search queue trigger**, 30 to 35 percent of a slice before the
   change: `item_search_index_queue_update`'s `WHEN` passed for every
   published row, and `search_index_queue_item()` serialized the old and new
   row to JSON to find that only the copy differed, then upserted a
   `search_index_queue` row for each one. After migration
   `20270103022819_search_queue_ignores_the_field_copy.sql` the trigger is
   not called at all for these rows, and the fill queues nothing
   (`RESULTS.md` counts the queue's upserts over a whole fill).
3. **The rest** (the comment statement trigger, planning, the phase update
   per slice) is a few milliseconds a slice.

The first serve of a freshly generated site paid all of this for every item;
after the change `generate` marks the fields first and the copy is written
as each item is inserted, so there is no fill at all (`RESULTS.md`).

Step 5 of the plan (larger or adaptive slices, skipping right rows) was not
tried: what remains is per row, the statement already skips right rows, and
a larger slice holds its row locks longer for no saving.

## How it was run

`explain.sh` (kept with the results as `explain/explain.sh`) reads the copy
expression for each type from the installed `trovato_item_filter_values()`
function, then for each type with 1,000 items or more and each of the two
slices runs, in one transaction it rolls back:

```sql
EXPLAIN (ANALYZE, BUFFERS, WAL, VERBOSE)
UPDATE item SET filter_values = <copy>
WHERE type = '<type>' AND id >= '<lo>'::uuid AND id < '<hi>'::uuid
  AND filter_values IS DISTINCT FROM <copy>;
```

The cold pass ran first on a fresh copy, the warm pass right after it on the
same copy, then the after build's `trovato migrate` applied the new migration
to that copy and the warm pass ran again.
