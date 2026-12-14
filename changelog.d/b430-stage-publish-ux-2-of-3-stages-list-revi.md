Editors can now review and publish a stage from the admin, without the command
line and without JavaScript. *Content, Stages* (`/admin/content/stages`, for
holders of `publish stages`) lists every stage with its changes, its conflicts
("2 need a decision") and its last publish. A stage's review page says in one
line what will go to Live, asks for a decision on each conflict in a plain
sentence with Skip (keep Live as it is) chosen by default, lists what is held
back and what it waits on, and lists what will publish, group by group, each
entry with who staged it and when (items and deletions), a compare with Live,
links to the item as Live and as the stage show it, and a discard. A confirm
step says it again in sentences and lists every Overwrite with what it loses;
the publish then writes exactly what was reviewed, or, when the stage or Live
changed in between, goes back to the review with the choices kept and nothing
written. A discard likewise removes what its confirm page showed, or nothing.
Each publish has a result page listing what was published, skipped and held
back, with links to the changed Live items and, for each item changed on Live,
a comparison of Live before and after the publish.

An item page now takes `?stage=<id>` to show the item as that stage (or Live,
by its id) shows it, for a holder of `use stages`, whatever stage the session
reads.
