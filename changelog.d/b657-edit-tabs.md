The public page of an item now says how to change it. Whoever may edit or
translate the item sees a slim bar above the page with View, Edit, Translate
and Revisions, each only when they may open it, followed by the tabs plugins
registered for the item. Until now nothing on the page did: an editor had to
find the item again in the content list, though the addresses had worked all
along. The front page has the bar too when it is an item, and an author who
may edit only their own posts sees it on those alone.

The bar is drawn by `templates/base.html`, outside every block and directly
after the stage preview banner, so every theme shows it with no change. A
theme with its own `base.html` copies the `item_tasks` part to show it. Edit
opens the admin form for whoever that form admits and the front end form for
anyone else; on a page read in another language Translate opens that
language's form. Each link asks what the page behind it asks, so none leads
to a refusal. Visitors, and members with no rights on the item, get the page
they got before, and a page with the bar enters no cache.
