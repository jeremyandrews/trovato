# Geocoding through a plugin: the `geo.geocode` slot

Store finders, event venues and directory sites need coordinates for addresses.
The kernel has no geocoder of its own; a plugin provides one for the vendor the
site chooses. The design is in [`docs/design/slots.md`](../design/slots.md).

## Choosing

Only the operator chooses, in the server's environment, and the server must be
restarted to change it.

| Setting | Default | Meaning |
|---|---|---|
| `SLOT_GEO_GEOCODE` | `builtin` | `builtin` (answers "not available"), `plugin:<machine name>`, or a chain such as `plugin:trovato_geo_nominatim,plugin:my_mapbox`. A provider at most once. |
| `GEOCODE_CACHE_DAYS` | `30` | Days a found address stays cached (1 to 3650). An address no provider knows is cached for one day. |

With nothing set, nothing changes: a lookup answers "not available" and a plugin
that asked leaves its point empty. A chosen plugin must be installed and enabled,
offer the slot (`[slots] provides = ["geo.geocode"]`) and implement
`tap_slot_geo_geocode`, or the server refuses to start and says which. It cannot
be disabled until the setting is changed. An enabled
plugin refused for its name ([plugin names](../plugin-development.md#plugin-names))
stops no start; the slot does not work until that is put right.

## The Nominatim plugin

`trovato_geo_nominatim` geocodes with [Nominatim](https://nominatim.org), the
OpenStreetMap geocoder. Enable it, set `SLOT_GEO_GEOCODE=plugin:trovato_geo_nominatim`
and set its two site variables (config key `plugin.trovato_geo_nominatim.<name>`):

| Variable | Default | Meaning |
|---|---|---|
| `contact_email` | none | Sent in the `User-Agent`, as Nominatim's usage policy requires. With the public endpoint and no contact, the plugin makes no request and answers temporary. |
| `base_url` | `https://nominatim.openstreetmap.org` | The endpoint; an `https` address (a self hosted Nominatim) or a loopback `http` one. Anything else is ignored. |

The public service allows at most one request a second. The plugin's manifest
declares that interval and the kernel enforces it, per server: calls to the
provider are spaced one second apart, and a lookup that would have to wait more
than two seconds for its turn gives up on that provider (so a burst of new
addresses fills some points and leaves others empty; the cache means each
address is asked once). For heavy use, run your own Nominatim and point
`base_url` at it, or write a provider for a paid vendor.

## Fallback and cache

Providers are tried in order. A temporary failure, a trap, a timeout or an
unreadable answer falls over to the next provider; a found address or a
"not found" ends the lookup, and so does a permanent refusal. Found addresses
and "not found" answers are cached in `geocode_cache`, keyed by a hash of the
normalised address (whitespace collapsed, case ignored), the country bias and the
language. Failures are never cached. The cache stores the hash and the provider's
answer, never the address text.

## Privacy

**The address leaves the site.** Whatever a visitor or editor typed as an address
goes to the vendor of the provider you chose, with the site's IP address and, for
Nominatim, the contact email. Check the vendor's terms and your privacy policy
before choosing one. A site that must keep addresses private should leave the
slot on `builtin`.
