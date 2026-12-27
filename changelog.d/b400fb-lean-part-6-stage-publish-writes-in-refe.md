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

A menu is now a tree at every write, and a menu link's parent is on Live or on
the link's own stage. A config import followed a link's parents only inside its
own files, so it could store two links under each other; two saves at the same
moment could do the same; an undo could put a link back on Live under a parent
Live no longer had; and an item moved to another stage left its menu link under
one that stayed behind. The database now refuses both, whatever writes the link.
A publish holds back a link whose parent will not be on Live and says so, and an
undo or a move hangs the link under the nearest link above that it may, or at the
top level. See UPGRADING.md for a query that lists links stored the old way.
