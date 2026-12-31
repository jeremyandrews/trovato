Menu links are items now (BG15 part 20). The rows of the table `menu_link` move to
items of the type `menu_link` under the ids they had, the table is dropped, and
every menu draws the same links, in the same order, with the same addresses and for
the same people as before. The upgrade needs planned downtime (`UPGRADING.md`).

A link to a page of the site keeps the page's id beside the address it was written
with, so it follows the page when its address changes. Every change of a link is a
revision. The menu screens, the menu tools, an item's menu settings, config export
and import, stages with their publish, undo and preview, and the rewrite of a
site's domain read and write the items, and a config set or an undo record made
before the upgrade still works after it. Links in a loop, which no page ever drew,
are kept and not shown, and the log names each.

Two rules moved with them. A link on a stage other than Live is seen only by the
people who may change the site's menus: the access rule had let anybody follow a
staged link to a page they could view, and with it read a title that was not
published. The rule, its SQL form and the Lean model agree on it. And a menu's tree
is kept free of loops by the kernel, which holds a lock on the menu while it checks
and writes a link, where a trigger on the old table did it.
