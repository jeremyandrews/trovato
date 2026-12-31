**Breaking change:** menu links are items of the type `menu_link`, under the ids they had, and the table `menu_link` is gone. Every menu looks as it did. The upgrade needs planned downtime. See `UPGRADING.md`.

**Breaking change:** a menu takes no link deeper than its `max_depth` and no more than 10,000 links. The menu screens, the menu tools and the item form say so.

**Security:** the title of a menu link on a stage other than Live could be read by anybody who could view the page it leads to. Only the people who may change the site's menus see it now.

A menu link whose address leads nowhere any more follows the page it led to, by the address that page has now.

A change of a menu link's text, place or page is a revision of it.
