The stage publish no longer carries the old copy model as a defence. Before,
the planner still looked for a staged item sharing another item's
`item_group_id`, reported it as a conflict of its own kind and refused the whole
publish; it also loaded and locked a Live row of every staged item's group and
checked it for Live edits. No writer has made such a row since stage edits
became pending revisions, and the B441 migrations converted every one that
existed, so all of that is gone: an item row on a stage is a new item, published
as it is, and a change to a Live item is only ever a pending revision of it.
That conflict code no longer appears in a review's JSON or the command line
review, and a publish runs one statement fewer while loading what it depends
on.
