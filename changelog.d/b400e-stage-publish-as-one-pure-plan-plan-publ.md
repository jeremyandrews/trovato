**Stage publish: Skip now skips, and item conflicts are reported.** Choosing
Skip for a conflict when publishing a stage used to change nothing: the
publish built the list of entities to skip and then wrote every one of them
anyway, so Skip behaved as Overwrite. A skipped alias, item or deletion now
stays where it is, and so does everything that depends on it (a skipped
item keeps its staged aliases and menu links on the stage). Overwrite
publishes, and Cancel with any conflict writes nothing.

Items had no conflict detection. Publishing a stage now reports an item it
deletes that was edited on Live after the deletion was recorded ("live was
modified after staging"), and an item that another stage also changes or
deletes ("also modified in" that stage), as it already did for config and
aliases. An editor sees these with the other conflicts and can Skip,
Overwrite or Cancel them.

A publish no longer leaves a reference pointing at nothing. Publishing a
stage that deletes an item now removes the item's URL aliases and the menu
links to it or to those aliases, as deleting a Live item directly always
has; before, they stayed on Live and led to a page not found. A staged alias
or menu link whose item is not going to Live (it is on another stage, or
gone) is no longer moved: it stays on its stage and is reported. A menu link
removed this way, or by a staged menu link deletion, hands its children to
its own parent rather than making them top level.

Underneath, a publish is now decided by one pure function from a snapshot
of the stage and Live to an ordered list of writes (`stage/plan.rs`), which
the database code carries out in one transaction and never goes beyond;
property tests hold its guarantees. `docs/design/stage-workflow.md`
section 9 has the details.
