A `grouptype` record imported with `trovato import --site` now finds its item
type among the site's own content types as well as the network's. It read the
network's `item_type` alone, so a site whose group type rested on a type the
site owned could not import it. The type is stored on the site; an import with
no site still reads the network's types only.

`trovato site role list` shows the roles a site holds and the permissions
stored for each, one grant a line or as JSON. `trovato site role remove` takes
permissions back, or deletes a role the site added; the roles every site has
are refused. `role add` and `role remove` print how many grants they changed,
so a setup script run again reports 0. `trovato site item list` lists one
site's items, read only, a page at a time by id, through the same scoped item
model the site's own requests read through.
