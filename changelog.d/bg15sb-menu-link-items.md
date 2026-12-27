A `Link` field value can name an item, `{"target_item": "<uuid>"}`, in place of an address. It prints the item's address as it is now, in the language of the page, and prints nothing to a viewer who may not see the item. A value with both an address and an item, or naming an item that is not on the site, is refused at its field. Plain `uri` values work as before. Search leaves out the text of a link to an item, and linking to a media item does not make it visible to anyone who could not see it.

The kernel can also store a menu link as an item, of the new kind `menu_link`, in one menu of one site. Nothing a visitor sees changes yet: pages and the menu screens still use the `menu_link` table, and a later release moves the links. `trovato generate --menu-links N` makes them for performance tests.

The migration stops with a message when a site already has an item type named `menu_link`. Rename that type and run it again.
