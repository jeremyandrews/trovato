# Geocoding with Nominatim

The `trovato_geo_nominatim` plugin turns an address into coordinates with
Nominatim, OpenStreetMap's geocoder. It fills the kernel's `geo.geocode` slot,
which plugins call to place an address on a map. The kernel has no geocoder
of its own. In this checkout no shipped plugin other than a test plugin asks
for geocoding, so on its own this plugin changes nothing a visitor sees.

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_geo_nominatim` /
`trovato plugin disable trovato_geo_nominatim`.

## Configuring it

Enabling the plugin does not route any lookup to it. The operator chooses the
provider in the server's environment and restarts the server:

```sh
SLOT_GEO_GEOCODE=plugin:trovato_geo_nominatim
```

While it is chosen, the server refuses to start if the plugin is not enabled,
and the plugin cannot be disabled until the setting is changed.
`GEOCODE_CACHE_DAYS` (default 30) sets how long a found address stays cached.

The plugin has no settings screen: its manifest declares no settings. It reads
two site variables, set through a config import (a file such as
`variable.plugin.trovato_geo_nominatim.contact_email.yml` with `key:` and
`value:`, then `trovato config import <directory>`):

- `plugin.trovato_geo_nominatim.contact_email`: sent in the `User-Agent`, as
  Nominatim's usage policy requires.
- `plugin.trovato_geo_nominatim.base_url`: the endpoint. Default
  `https://nominatim.openstreetmap.org`. Any `https` address (your own
  Nominatim) is accepted; anything else except a loopback `http` address is
  ignored and the default is used.

The kernel spaces calls to this provider one second apart, as the public
service asks. A self hosted Nominatim on a private network also needs the
operator to allow it, for example
`PLUGIN_HTTP_PRIVATE_ALLOW=trovato_geo_nominatim@10.0.0.7:443`.

## Permissions

The plugin declares no permissions.

## With nothing configured

While `SLOT_GEO_GEOCODE` does not name it, the plugin is never called and every
lookup answers "not available". Chosen with no contact email and the public
endpoint, it makes no request and answers a temporary failure, so the next
provider in the chain is tried, or the point stays empty. Failures are not
cached.

## More

- [Geocoding through a plugin](../deployment/geocoding.md): fallback, the
  cache and privacy.
- [Provider slots](../design/slots.md): the design.
