# B575ac: the item form main menu test

## item_form_menu_test::the_item_form_puts_the_item_in_the_main_menu

**Seen:** the last assertion ("the main menu shows the link") failed once on
main, CI run 49509872815, Test shard 2 of 4. The `menu_link` row was written;
the front page still rendered a main menu without it.

**Shared:** the process wide config menu cache (`CONFIG_MENUS` in
`crates/kernel/src/menu/navigation.rs`). Every test in the target renders pages
and most save menu links against one process.

**Cause, in the product (the interleaving the code allows; the failing run was not traced, so it is the most likely explanation, not an observed one):** `config_menus` read the cache, on a miss loaded
`menu_link` from the database, then inserted the result. A save that commits
and calls `invalidate_config_menus()` between the load's read and its insert
cleared an empty cache, after which the insert put the pre-save menus back.
The next render hit them for up to the 300 second TTL. Any concurrent render
(another test, or a visitor in production) can do this to any menu link save.
The menu cap, page cache and stage are less likely: the link is written on Live and
the render that missed it served pre-save menus from the cache.

**Forcing test:** `menu::navigation::tests::a_fill_that_began_before_a_clear_is_not_stored`
(unit test, no database). It runs the fill that `config_menus` itself uses, clears the cache from inside the load as a save does,
and asserts the cache stays empty. Without the
guard the entry is stored and the test fails.

**Fix:** a clear epoch. A fill takes the epoch before its read and stores only
if the epoch is unchanged; the check and insert, and the epoch bump and
`invalidate_all`, each run under one mutex, so no clear falls between a check
and its insert. No retry, sleep or serialisation of renders.

## Not measured

The build host for this change had no PostgreSQL server, so the 20 run tables
of the target and shard could not be produced here (`b575ac-before.md`,
`b575ac-after.md` are not written). CI's Flake gate and shard runs on the pull
request are the evidence for the integration target.

## Revert check

With the guard disabled (`if *current == epoch || true`, run before the fill was factored out) the forcing test
fails: `a read from before the clear was stored` at
`crates/kernel/src/menu/navigation.rs:881`. With the guard it passes.
