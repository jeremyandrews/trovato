On a `host` mode install one site can no longer starve another on the
request path. Every request a site's own host answers, static files and
probes aside, now counts in a request budget of the site's, and every write
in a stricter write budget too, beside the per address and per account
buckets and in the same Redis call: no extra round trip and no SQL. A site
over its budget gets the ordinary `429` with `Retry-After` on its own host
and no other site notices. The defaults, 30,000 requests and 1,200 writes a
minute, are set so a busy real site never meets them; `rate_limit.site` and
`rate_limit.site_writes` change them for every site, and `trovato site
limits` gives one site its own, live on every server within a second. The
network host and a single site have no site budget.

The redirect cache and the exact alias cache keep their one 10,000 entry
cap, and each site now holds at most a fifth of it. One site asking for many
distinct paths used to fill the redirect cache, after which no other site
could cache anything, and to push other sites' alias answers out; now it
fills its own share and pays its own misses. A single site and the network
host keep the whole cap. A gather save on a site rebuilds that site's router
only, where it rebuilt every site's; a shared gather still rebuilds them all.
Measured with two sites, one flooding: the quiet site's redirect cache hit
rate stays at 0.80, where it fell to 0.46 without the shares.
