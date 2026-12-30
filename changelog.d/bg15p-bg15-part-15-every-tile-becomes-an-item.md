Every tile is an item, with a placement that says where it shows, and the table
`tile` is gone. A tile was the last thing an editor writes that was not an item:
its words had no revisions, it could be in one region only, and its rules, menus
and gathers sat in JSON that nothing checked. The upgrade makes each tile an item
of its type and one placement, both under the id the tile had, and every page
draws what it drew. Rules keep their meaning: the characters the placement
patterns read as syntax are escaped, and what hid a tile everywhere still does.
The one exception is a path rule with an encoded character that an address may
also hold as it is: `/a%2Fb` now matches `/a/b` too. That, and whatever else
cannot be carried over as it stood, is named in the log, or stops the upgrade
before anything has changed. The tile screens, the tile tools, `trovato import`
and `tile.*.yml` files read and write as before. This is an upgrade with planned
downtime (UPGRADING.md), and a plugin with SQL of its own on `tile` has to change.

A path pattern of a tile was compiled again for every page that asked about it,
which cost up to 1.5 ms each. Compiled patterns are now kept in the process by
their own text, within a bound of memory. As long as they fit in it, a page after
the first compiles nothing, two sites with the same pattern share it, and a save
has its patterns ready. A page that spends more than 50 ms compiling says so in the log, at
most once in ten minutes for a site. The patterns of fields are kept the same way: their
store threw all of them away each time it was full, and now drops one.
