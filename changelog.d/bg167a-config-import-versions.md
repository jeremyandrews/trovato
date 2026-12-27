Every config import keeps a version. An import wrote a version of an item only
when the item's type was moderated. For every other type it overwrote the row:
the words it replaced were gone, the history showed words that were not on the
page, and a stage that held a change to the item saw no conflict and published
over what was imported. An import now writes a version for every item it creates
or changes, by the `system` account with the log line `Config import`, and none
for an item its file leaves as it is, so importing the same files again adds
nothing.

Words that no version holds are kept too. An import records them as a version
before it overwrites them, and the upgrade gives a version, once, to every item
whose title or fields are not those of its current version, or that has none. It
runs while the site is served, 10,000 items at a time, and changes no page. A
draft that waits beside a published item still waits. A stage that holds a
change to an item the upgrade repaired reports a conflict when it is published,
because Live changed under it and nothing had said so. `UPGRADING.md` says how to
find the items first.

The media items an import makes for its files, and the alternative text it adds
to one, have a version as well.
