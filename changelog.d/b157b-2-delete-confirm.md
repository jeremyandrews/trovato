An item can be deleted from its own pages, after a confirmation. `/item/{id}/delete`
was a POST for the JSON API only, with no page to confirm on, so the only
delete control was the admin content list's row button. An author who may
delete their own post (Drupal's `node/N/delete`) had no way to reach it, and
an old link to a delete page was a 404. `GET /item/{id}/delete` is now a
confirmation page in the site theme: "Are you sure you want to delete
{title}?", "This action cannot be undone.", a Delete button and Cancel back to
the item. A theme can override it with its own `item-delete.html`. The page is
there for whoever the item's own access check lets delete it. Its form posts
to the same address with its own token through the form pipeline, deletes,
and lands on the front page with "{type} {title} has been deleted.". A POST
with the `X-CSRF-Token` header and no form body is still the JSON API, with
the same answer as before. Both edit forms (`/item/{id}/edit` and
`/admin/content/{id}/edit`) now show a Delete link beside Save, to their own
confirmation page, for a user who may delete the item.

An item's alias followed by `/edit`, `/delete` or `/revisions` now reaches
that item's task page with a 307 redirect. For example, an imported site keeps
`/node/96` as an alias of the item, so `/node/96/edit` and `/node/96/delete`
work as they did on the original. The lookup runs in the alias fallback,
which only sees paths that nothing else answered, so it adds no query to
viewing a page. `item_delete_confirm_test` covers the page, its refusals, the
tokenless post, the unchanged JSON delete and the task redirects.

The alias task redirect is only for a visitor who may view the item. To
anyone else `<alias>/edit` is a 404, as the alias itself is, so the
redirect does not give away the id of an item they cannot see.
