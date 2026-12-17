On a `host` mode install the network host now has a share of the redirect
cache and the alias cache like any site; before, a flood of distinct paths on
the network host could fill either cache whole. Every share is a setting
now: install wide with `trovato site limits --default-cache-share` (the
`rate_limit.site_cache_share` setting, or `TROVATO_RATE_LIMIT_SITE_CACHE_SHARE`),
per site and for the network (`default`) with `trovato site limits <site>
--cache-share`, from 1 to 100 percent, a fifth by default, live within a
second. A lowered share evicts nothing.

Each server now counts, per site, the requests and writes its budgets
refuse, the requests the per address limit refuses on its host, and the
cache entries skipped at its share: one in-memory addition per event,
flushed once a minute into hourly Redis totals kept nine days, with one
warning per site and kind every 15 minutes rather than a line per event.
Network administrators read them at `/admin/network/limits`, or with
`trovato site limits --report`: the sites that met a limit in the last seven
days, busiest first, the limits each has, how full its cache shares are, a
mark for a site that meets one nearly every hour, and the command that
changes its limits. `/metrics` counts the same events install wide as
`trovato_site_limit_events_total`.
