The item forms have menu settings. A page could only be put in the main menu
from the menu admin after it was saved, because no item form offered a menu
link. Drupal's node form has "Provide a menu link". The item form pipeline
(`item_form::build`) now adds a "Menu settings" section to all four item
forms (`/item/add/{type}`, `/item/{id}/edit`, and the two admin forms) for a
user who may edit the menus (`administer site`, the permission the menu admin
asks for). The section has "Provide a menu link", a link title (empty uses
the item's title), a parent (the main or footer menu, or a link in one) and a
weight. An existing link to the item fills it in. On save,
`item_form::apply_menu` creates the item's link to `/item/{id}` through the
menu link service, or updates it, or removes it when the box is unchecked.
The service audits each write and refreshes the menus. A posted link from a
user without the permission is ignored. Viewing an item runs no extra
queries. For a menu editor, the form and its save each read the two menus'
links (two queries). `item_form_menu_test` covers creating, updating and
removing the link, and the permission.

The parent select leaves out the item's own link and every link under it,
and the save refuses them as a parent too. Without that, picking a child of
the item's link wrote a parent cycle, which takes the link and everything
under it out of the rendered menu. The menu admin already refused that
(`admin_menu::descendants_of`, now shared).
