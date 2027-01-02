Every site has its own gathers, the lists its pages, feeds and tiles show. A site's
owner can change any of them at `/admin/gather` on the site's host, those that ship
with the system and its plugins too, and put a changed one back as shipped. No other
site sees the change, and what the main site changes reaches no other site. Until now
one row served a listing on every site, only the operator could change it, for
everyone at once, and a site could not use an id another site had.

A gather the main site writes is the main site's. "Copy to new sites" on its form
gives each new site a copy, and `trovato site adopt-template <site> gather <id>` gives
one to a site that exists. An AI agent puts a gather back with the tool
`gather_restore`.

**Breaking:** this upgrade needs planned downtime and a backup first: see
`UPGRADING.md`. Every site shows after it what it showed before.

`trovato config import --site` loads one folder into several sites when it holds a
gather or a tile: another site's gather id or tile name is no longer refused. An
import without `--site` writes the main site's gathers and leaves every other site's as
they are. Two gathers are refused one address only when one site serves both, and the
message names no other site's.

A clone of a gather takes none of the addresses of its source: no route, no feed and no
canonical URL. It answers at `/gather/{id}` until it is given its own.

A shipped gather can no longer be deleted, which took it from every site until an
upgrade brought it back.

On a hosted network a gather change drops only its own site's cached pages, at the CDN
too: pages carry the tag `site:<uuid>` of their site beside `site`.

Every gather stays in memory. An install with more than 1,000 answered "not found" for
some of them until the next reload.
