An operator can now see exactly what publishing a stage will change and
publish exactly that. `trovato stage review <stage>`, `GET
/api/v1/stages/{id}/review` and the MCP tool `review_stage` list the new,
changed and deleted items, the aliases and menu links, each deletion with the
Live aliases and menu links it removes, each conflict with what Skip keeps and
what Overwrite loses ("Overwrite replaces the Live edit Anna made on 1
December."), and what stays on the stage and why, with a fingerprint.
`trovato stage publish <stage> --fingerprint <hex>`, `POST
/api/v1/stages/{id}/publish` and `publish_stage` publish only if nothing
changed since that review; otherwise nothing is written and the new review is
returned (409 from the API). A conflict nobody names is skipped, never
overwritten. Each publish leaves a permanent record holding Live's revision of
every item before and after (`trovato stage publishes`), and one entry can be
discarded from a stage without touching Live (`trovato stage discard`, `POST
/api/v1/stages/{id}/discard`, `discard_from_stage`). The new `publish stages`
permission covers review, publish and discard; a migration grants it to every
role holding `administer site`. Until now a stage publish was reachable only
from tests.

A reviewed publish now holds to what was reviewed in the cases it missed. The
publish locks the Live copy of every staged item until it commits, so a Live
edit in flight is waited for and then makes the review stale, where before it
could land between the fingerprint check and the commit unseen. The
fingerprint also covers each staged menu link's title, menu, weight and hidden
flag, which reach Live with the link but were not part of what it hashed, and
the review reads in one repeatable read transaction, so it never mixes rows
from two moments. Every publish that writes is recorded, including one through
`publish_with_resolution`, which now runs the same code as a reviewed publish.
A failed publish phase names the phase and leaves the database's error in the
server log instead of returning it to an API or MCP caller. A conflict no
longer names the item's author as the editor of a Live change its revision
does not record. Review and discard are refused on a blog's own host, as
publishing already was. Discarding a staged menu link that a link on Live or
another stage hangs under is refused, since the delete would have changed that
link. A stage holding only a URL alias or a menu link now shows as having
changes, answered for every stage in one query. `trovato stage publishes`
reads a deleted stage's records by its UUID, and lists records without loading
each one's plan and items.
