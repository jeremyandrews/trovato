**Behavior change:** an exact URL alias now wins over a gather route pattern, so an item aliased `/trips/paris-2026` is served there even though a `/trips/{year}` gather route also matches it.

Gather tiles can take the page's route arguments: a `gather_query` tile with `"route_args": true` (the tile form's "Use the page's route arguments") runs its gather with the arguments of the gather route page it is shown on.
