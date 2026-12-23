# Cloudflare cache purge

The `trovato_cdn_purge_cloudflare` plugin tells Cloudflare which cached pages
to drop when your site changes. Each time a write changes what a visitor sees,
the kernel names the cache tags it touched, and this plugin calls Cloudflare's
`purge_cache` API for them. Use it when the site sits behind Cloudflare and
caches public pages there.

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_cdn_purge_cloudflare` /
`trovato plugin disable trovato_cdn_purge_cloudflare`.

## Configuring it

An administrator opens the plugin's settings
(`/admin/plugins/trovato_cdn_purge_cloudflare/settings`). The screen exists
only while the plugin is enabled.

- **Zone ID** (`zone_id`): the Cloudflare zone to purge.
- **API token** (`api_token`): a token scoped to Cache Purge on that zone. It
  is a secret: the screen never shows the stored value, and
  `trovato config export` writes an `env:` reference in its place.

Named tags are sent in requests of at most 30 tags each. A purge of everything
is one `purge_everything` request. An answer without `"success": true` (even
with status 200), or a network failure, is retried by the plugin queue.

Purges go through the plugin queue, which drains on each cron run (every 300
seconds by default). For faster purges, turn on the resident queue runner at
**Reports, Cron** (`/admin/reports/cron`) or with `trovato queue-runner enable`.

The kernel side has settings of its own: `EDGE_CACHE_S_MAXAGE` must be above 0
for pages to be marked public at all, and `EDGE_CACHE_TAG_HEADER=Cache-Tag`
makes the tags match what Cloudflare stores. An administrator with
`clear caches` or `administer site` can also purge by hand at
**Configuration, Performance** (`/admin/config/performance`).

## Permissions

The plugin declares no permissions.

## With nothing configured

Enabled with no zone ID or no token, the plugin still queues every purge, then
drops each one when the queue runs, sending nothing and retrying nothing. The
server logs one warning per process the first time the unset setting is read.
The manual purge form still says "Purge sent", because the plugin took it.

## More

- [Behind a CDN](../deployment/cdn.md): which pages are cached, the tags, what
  each write purges, and the Cloudflare setup steps.
- [The plugin queue](../plugin-queue.md): when queued work runs.
