An item's web address now belongs to its revision (BG15x). Changing an item's
address inside a stage used to leave the old address answering in that stage,
and publishing the stage kept the old address beside the new one, because the
address was a row of `url_alias` that no revision knew of. Now a revision
records the address it gave its item (`item_revision.alias`), a stage's change
is the stage's alone until it is published, the old address keeps answering on
Live meanwhile and no longer answers in the stage, a discard leaves Live as it
was, and undoing a publish brings the old address back. An address removed in
a stage goes from Live at publish. A revert to a revision saved from now on
restores its address.

Every address of an item is claimed, so no other item can take it, on Live or
in any open stage, by the item form, the JSON API, an import or a config import.
A taken address used to be logged and the item saved without it; the form now
shows the error on the URL Alias field, the JSON API answers its field error
with the code `unique`, and nothing is saved. An automatic address still takes
the next free suffix. A translation's address can be changed on Live only. The
upgrade needs downtime: see `UPGRADING.md`.

The stage's row of an item's address and its removal of the Live one go with
the item's pending revision: a publish that skips the revision keeps the Live
address, and a discard of either alone is refused. A stage can make one of
the item's extra Live addresses its address. A draft ahead of the published
revision writes its address with the draft or not at all. A Live save that
follows the type's pathauto pattern, and the versions a config import writes,
record the address they end at. Stage listings link to the address the stage
answers at, and the alias screens refuse a delete from a stage as they refuse
a change.
