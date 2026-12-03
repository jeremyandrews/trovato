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
