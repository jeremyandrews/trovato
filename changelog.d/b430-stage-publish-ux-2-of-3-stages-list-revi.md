Editors can now review and publish a stage from the admin, without the command
line and without JavaScript. *Content, Stages* (`/admin/content/stages`, for
holders of `publish stages`) lists every stage with its changes, its conflicts
("2 need a decision") and its last publish. A stage's review page says in one
line what will go to Live, asks for a decision on each conflict in a plain
sentence with Skip (keep Live as it is) chosen by default, lists what is held
back and what it waits on, and lists what will publish, group by group, each
entry with who staged it, when, a compare with Live and a discard. A confirm
step says it again in sentences and lists every Overwrite with what it loses;
the publish then writes exactly what was reviewed, or, when the stage or Live
changed in between, goes back to the review with the choices kept and nothing
written. Each publish has a result page listing what was published, skipped
and held back, with links to the changed Live items and to compare their Live
revisions before and after.

The screens read a review as groups of entries (`StageReview::groups`, in
`stage/groups.rs`): one registered kind per group, today Items, URL aliases,
Menu links and Deletions, and every entry addressed by its key. No route or
template names a kind, so when menu links and aliases become stage revisions
they change one registration each, not the screens. A publish record now keeps
those groups (a new `stage_publish.groups` column, defaulting to empty for the
publishes recorded before), which is what its result page lists.
