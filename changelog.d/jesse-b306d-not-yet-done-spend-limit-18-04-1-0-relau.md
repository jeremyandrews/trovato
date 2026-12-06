A site builder moving off Drupal gets three things that did not exist before:
a 404 log, cloning an item into a draft, and a per content type switch for
items that should never answer at their own address.

The addresses a visitor requested that the site could not find (a `GET` or
`HEAD` that ended in a 404, outside the system paths and the ignore list) are now
recorded, aggregated per blog, path and language rather than one row per hit, with a
report at `/admin/reports/page-not-found` that turns an entry straight into a
redirect. The log never waits on the database on the request path: a hit is
handed to a bounded channel and dropped if the channel is full, the same
shape the site log already used, and a background task coalesces and writes
batches. It stores no IP address, user id, user agent or query string.

An editor can clone any item they may view into a new, unpublished draft of
the same type, fields, author (the person cloning it, not the original
author) and language, through `/admin/content/{id}/clone`, gated on a new
`clone {type} content` permission every content type carries on the
permission grid. A file an item references is pointed at again rather than
duplicated, and the clone can carry every translation of the source, each
retitled the same way the clone itself is.

A content type can now say its items have no standalone page: unchecked, an
item answers 404 at its own address to an ordinary visitor (an administrator
still sees it, with a warning), is left out of the sitemap, and is left out
of both search backends. It still appears anywhere it is embedded, referenced
or listed, since the setting only ever gates the item's own page. The switch
defaults to on, so every existing site answers exactly as it did before.
