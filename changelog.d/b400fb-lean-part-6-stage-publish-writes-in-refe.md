Skipping a change when publishing a stage, or undoing a publish, now keeps
everything that belongs to it. A page and the URL aliases and menu links that
lead to it stay together:

- An alias or menu link you skip keeps its page. Before, when the same stage
  deleted the page, the alias was deleted with it even though you had chosen Skip
  and the review said "Skip keeps the Live URL alias". The usual way to meet it
  was an undo: publish a new page with an alias, edit the alias on Live, then undo
  the publish with Overwrite for the page and Skip, the default, for the alias.
  The page's deletion is now held back, reported under the new conflict code
  `needed_by_skipped`, and goes once you choose Overwrite for both.
- A page whose deletion you skip keeps all its aliases and menu links. Before, an
  undo that left a page on Live still took its address away.

The cause was in the publish plan. Deleting an item removes every alias and menu
link that leads to it, so that none is left leading nowhere, and the function that
lists them left out the staged rows a resolution skips but never looked at the
Live ones. The deletions a stage records of single aliases and menu links were
planned without looking at the item at all.

One path can be the alias of two pages, one per language. Deleting one of them no
longer takes a menu link with that path when you skip the alias of the other. A
menu link to `/item/{id}` is a link to that page only, even if someone made an
alias spelled the same, and a staged one no longer waits for such an alias.

A menu is now a tree at every write, and a menu link's parent is on Live or on
the link's own stage. A config import followed a link's parents only inside its
own files, so it could store two links under each other; two saves at the same
moment could do the same; an undo could put a link back on Live under a parent
Live no longer had; and an item moved to another stage left its menu link under
one that stayed behind. The database now refuses both, whatever writes the link.
A publish holds back a link whose parent will not be on Live and says so, and an
undo or a move hangs the link under the nearest link above that it may, or at the
top level. See UPGRADING.md for a query that lists links stored the old way.

What the publish plan promises is now proven, not only tested:

- It writes in an order where nothing points at what is not there yet.
- It leaves no new alias or menu link on Live leading to a page that is gone. A
  stage that deletes only an alias, not its page, still leaves a menu link through
  it, as deleting an alias by hand does.
- It writes nothing on Cancel.
- It leaves alone what you skip, and a page whose deletion you skip keeps its
  aliases and menu links. A menu link that stays while its parent is deleted moves
  up to the nearest link above.
- It reports an item, alias, menu link or config entity it changes that also
  changed elsewhere, and touches only what the stage holds or deletes.
- It shows nobody an item the access rule does not allow.

The proofs are in `verification/`, start from the menu rule above, and say nothing
of older menu data that breaks it. A test on every pull request compares the code
with the model they are about.
