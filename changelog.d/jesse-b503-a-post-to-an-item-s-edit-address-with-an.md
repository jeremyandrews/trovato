**Security.** A form post to an item's edit address by someone who may not edit it is refused before the form is processed: 404 when they may not see the item either, 403 when they may.

The update route re-rendered the edit form, built from the stored item and taking the edit lock, on an expired form or a preview before asking whether the requester may edit, so a stale post disclosed the item's fields and could hold its lock. The route now asks the edit decision right after loading the item, through the same refusal the edit form uses, before the form pipeline and its CSRF check run.
