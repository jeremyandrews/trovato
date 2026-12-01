Saving an item through a form now lands on the item. The item add and edit
forms (`/item/add/{type}`, `/item/{id}/edit`) answered a browser's post with
the JSON `ItemResponse` (B154): the handlers served the form and the JSON API
with one response, so an editor saw raw JSON, no "has been created" message and
no redirect. A form post is now a 303 to the item, at its alias when it has
one, with "{type} {title} has been created." or "... has been updated." shown
there. A JSON body still gets the JSON answer it always had. The admin add and
edit forms (`/admin/content/add/{type}`, `/admin/content/{id}/edit`) landed on
`/admin/content`; they land on the item too, as Drupal lands an editor on the
post they saved. The comment pages' "the item's own address" helper moved to
`routes::helpers::item_path` so the forms use the same one.

Every item form has the URL alias input now. Only `/item/{id}/edit` added it,
as a route-specific element, so an alias could not be given when an item was
created, and the admin forms had none at all. `item_form::build` adds it for
all four, and `item_form::apply_url_alias` applies it on every save path: on an
add form a value replaces the automatic alias and an empty field keeps it; on
an edit form an empty field removes the aliases, as before, and an unchanged
one is not written again. A JSON create's `url_alias` is now applied as well;
it was read and ignored.

`item_save_landing_test` pins the landings, the JSON answer, the alias on the
add forms, and an image upload from the item form followed by the save: the
widget sends the page's token, so the form's own token is still good (the
single-use form token was spent by the upload before #366).

An alias can no longer name another site. `normalize_path` kept `//host/x`
as written, and a browser reads that as another host, so an item's alias was
an open redirect wherever the item's address is a redirect target: after a
comment is posted, and now after a save. A new alias has its leading slashes
and backslashes collapsed to one, and `helpers::item_path` does not follow a
stored alias that is not a path on this site, falling back to `/item/{id}`.
