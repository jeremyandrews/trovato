# Maps: the tile server

A Trovato site draws maps (the `map` look, and plugin pages that write the
map markup; [display.md](../design/display.md), "Maps") from tiles, the small
images a map is made of. The visitor's browser asks one tile server for them
directly. The kernel neither proxies nor stores tiles.

## Settings

Read once at start; a change needs a restart.

| Setting | Default | Meaning |
|---|---|---|
| `MAP_TILE_URL` | `https://tile.openstreetmap.org/{z}/{x}/{y}.png` | The tile address. Empty turns maps off for the install. |
| `MAP_TILE_ATTRIBUTION` | `© OpenStreetMap contributors` | The words every map shows in its corner. Required when `MAP_TILE_URL` names another server. |
| `MAP_TILE_ATTRIBUTION_URL` | `https://www.openstreetmap.org/copyright` with the default server, else none | Where the attribution links. |

A tile address that is not `https`, lacks `{z}`, `{x}` or `{y}`, or holds
another placeholder (such as `{s}`), a space, a quote, a `;` or a fragment
(`#`) stops startup with a message naming `MAP_TILE_URL`, as other bad
settings do. So does a host that is not one plain name (a wildcard, a
placeholder, an account) or a placeholder in the port: every tile must come
from the one origin a map page allows. So does another server named
without `MAP_TILE_ATTRIBUTION`, and an attribution link that is not an
`http` or `https` address. The message never repeats the address, which may
hold a key for the tile service.

## What the setting changes

- Only a page that has a map allows images from the tile server: its
  Content Security Policy gains the server's origin in `img-src`, and no
  other page's does. This holds for a page served from the page cache.
- The page loads Leaflet (served from the site, `static/vendor/leaflet/`)
  and asks for tiles only when a map comes near the window.
- With maps off, a page with a map shows its list of places, each with its
  "open in maps" links, and loads nothing for the map.
- The page cache keeps pages written under other tile settings apart: after
  a restart with another server, another attribution or maps off, no page
  cached before is served.

## Using OpenStreetMap's own server

OpenStreetMap's tile servers are run by volunteers and donations, under the
tile usage policy <https://operations.osmfoundation.org/policies/tiles/>: a
site with light traffic may use them, shows the attribution (the kernel
always does), and must not ask for tiles in bulk. A busy site should name a
commercial or its own tile server with `MAP_TILE_URL`.

## Privacy

A page with a map sends the visitor's IP address, user agent and the site's
origin to the tile server. What to say in a privacy notice is in
[privacy-and-consent.md](../design/privacy-and-consent.md), "Maps and the tile
server".
