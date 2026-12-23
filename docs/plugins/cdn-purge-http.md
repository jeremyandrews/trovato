# HTTP cache purge

The `trovato_cdn_purge_http` plugin tells a cache which pages to drop when
your site changes, by sending a plain HTTP `POST` to an address you choose.
Use it for a cache that accepts such a request: Varnish behind a small script,
a Fastly purge webhook, or an internal cache.

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_cdn_purge_http` /
`trovato plugin disable trovato_cdn_purge_http`.

## Configuring it

An administrator opens the plugin's settings
(`/admin/plugins/trovato_cdn_purge_http/settings`). The screen exists only
while the plugin is enabled.

- **Purge URL** (`url`): where each purge is sent, up to 2048 characters.
- **Bearer secret** (`secret`): optional. When set, it is sent as
  `Authorization: Bearer <secret>`. The screen never shows the stored value,
  and `trovato config export` writes an `env:` reference in its place.

The body is JSON, either `{"tags": ["site", "item:<uuid>"], "all": false}` or
`{"tags": [], "all": true}`. Any `2xx` answer is success. Any other status, a
timeout (10 seconds) or a network error is retried by the plugin queue.

Purges go through the plugin queue, which drains on each cron run (every 300
seconds by default). For faster purges, turn on the resident queue runner at
**Reports, Cron** (`/admin/reports/cron`) or with `trovato queue-runner enable`.

The site refuses to send to a private or loopback address. If your cache is on
one, the operator allows that one destination for this plugin and restarts:

```sh
PLUGIN_HTTP_PRIVATE_ALLOW=trovato_cdn_purge_http@10.0.0.5:6081
```

The kernel side has settings of its own (`EDGE_CACHE_S_MAXAGE`,
`EDGE_CACHE_TAG_HEADER`), and an administrator with `clear caches` or
`administer site` can purge by hand at **Configuration, Performance**
(`/admin/config/performance`).

## Permissions

The plugin declares no permissions.

## With nothing configured

Enabled with no purge URL, the plugin still queues every purge, then drops
each one when the queue runs, sending nothing and retrying nothing. The server
logs one warning per process the first time the unset URL is read, not one per
purge. The manual purge form still says "Purge sent", because the plugin took it.

## More

- [Behind a CDN](../deployment/cdn.md): which pages are cached, the tags and
  what each write purges.
- [Reaching private addresses](../plugin-development.md#reaching-private-addresses-from-plugins):
  the `PLUGIN_HTTP_PRIVATE_ALLOW` entry formats.
