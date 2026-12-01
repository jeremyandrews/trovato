The item forms have menu settings. A page could be put in a menu only from
the menu admin, after it was saved, because no item form offered a menu link.
All four item forms now have Drupal's "Provide a menu link" for a user who
may edit the menus (`administer site`): a link title (empty uses the item's
title), a parent (the main or footer menu, or a link in one) and a weight. An
existing link to the item fills them in. Saving creates, updates or removes
the item's link, and the menus show the change. Viewing an item runs no
extra queries.
