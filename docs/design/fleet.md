# The Fleet: 100,000 Sites per Operator

Status: decided (BG82). Design only: nothing here is built, and nothing has
been applied to any cloud account. The parts at the end are the work, each
its own prompt.

Read against `origin/main` at `393399d5`.

## Goal

One operator runs 100,000 hosted sites. A site lives on an **install**: one
Trovato deployment with its own Postgres database, its own Redis logical
database and its own file prefix, holding many sites by host name
(`docs/design/hosted-tenancy.md`). The **fleet** is many installs, and the
**fleet layer** is what this document designs: the registry of which install
holds which site, the routing of a host name to its install, creating and
retiring installs, placing and moving sites, upgrading every install, the
alerts, and what the operator still does by hand.

**The economics it designs against.** About 6,500 sites cover one salary;
about 15,000 sites per person is the margin floor; 100,000 sites per person is
the goal. Every decision below is judged by two questions: does it hold at
100,000 sites, and does it stay inside one person's week.

**The two ends.** The per install limit is BG64's to measure, and BG64 has not
run. This design is drawn at both ends of the plausible limit and says where
each decision changes between them:

| | Small installs | Large installs |
|---|---|---|
| Sites per install | 250 | 2,000 |
| Installs at 15,000 sites | 60 | 8 |
| Installs at 100,000 sites | 400 | 50 |

The two numbers are the **fill target**, what an install holds when placement
closes it: 80% of the limit BG64 measures (a measured limit of about 310 or
2,500). Every count below (installs, waves, connections, cost) is at the fill
target, so it is what the fleet actually runs; the fleet also keeps two open
installs per region partly filled (decision 4), a rounding error at either
size.

**The first rule: the control plane never serves.** Serving a site never
depends on the fleet layer being up. An outage of the registry, the router's
control side, or the fleet tooling stops changes (creates, moves, upgrades,
new custom domains); it never stops a read or a write on a site. Every
decision below is checked against this rule, and "Failure domains" lists what
each piece does when it is down.

**Words.** *Site*: one hosted site (a `tenant` row). *Install*: one Trovato
deployment (today an entry of the `sites` map in
`deploy/aws/envs/<env>/terraform.tfvars`; the word "site" in `deploy/aws/`
means an install, a name this design leaves to the code parts). *Cell*: the
shared data unit several installs live on, one RDS instance and one Valkey
replication group (decision 3). *Region*: one AWS region's platform, one EKS
cluster and its front door. *Registry*, *router*, *fleet tool*: decisions 1, 2
and 3.

## What `main` does today (rechecked at `393399d5`)

The prompt's four facts, each rechecked with file and symbol; where a fact
changed or was imprecise, it says so.

1. **One install per region, sites moved by export and import "later work".**
   True. `docs/design/production-hosting.md`, decision 1 ("A second region
   later (US)"): "One install per region, never one install across regions",
   the same OpenTofu modules applied per `envs/` directory, "A site lives in
   exactly one region; Cloudflare (BG17 custom domains) points each site's
   host names at its region's origin. Moving a site is export from one install
   and import into another (later work)." Its "What this does not build"
   lists "Moving sites between regions: later work". Precision: "one install
   per region" there means one `modules/install` platform per region, which
   holds several Trovato installs (decision 15 of that document), not one
   Trovato deployment.
2. **An install is an entry of `sites`; one RDS instance and one Valkey group
   are shared.** True, with numbers:
   - `deploy/aws/modules/install/variables.tf`, `variable "sites"`: each entry
     has `hostnames`, `mail_domain`, `github_repository`, `redis_db` and
     optional `hosted`. Its validation refuses a `redis_db` outside 0 to 15
     ("Each site needs its own redis_db between 0 and 15"), so **one install
     platform holds at most 16 installs**. The 16 is the tofu check, matching
     ElastiCache's default `databases` of 16. That parameter is modifiable
     ("Permitted values: 1 to 10000 / Default: 16 / Modifiable: Yes / Changes
     take effect: After Restart",
     https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/ParameterGroups.Engine.html),
     and `deploy/aws/modules/cache/main.tf` (`aws_elasticache_parameter_group.this`,
     family `valkey8`) sets no parameter, so the default holds. Cluster mode
     would allow database 0 only (same page); the group is cluster mode
     disabled (`aws_elasticache_replication_group.this`, `num_cache_clusters`).
   - The database per install is made by
     `deploy/aws/kubernetes/dba/create-site.sql` on the one instance of
     `deploy/aws/modules/database/main.tf` (`aws_db_instance.this`); its
     parameter group (`aws_db_parameter_group.this`) leaves `max_connections`
     at RDS's default, `LEAST({DBInstanceClassMemory/9531392}, 5000)`
     (https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/CHAP_Limits.html),
     which `production-hosting.md` decision 3 puts at about 400 for
     `db.t4g.medium` and about 1,700 for `db.m8g.xlarge`.
   - The connection budget is pods times `DATABASE_MAX_CONNECTIONS` (`"10"`,
     `deploy/aws/kubernetes/site/30-config.yaml`) per install, with pods
     between `web_min_replicas` 3 and `web_max_replicas` 6 in the launch
     profile (`deploy/aws/modules/install/profiles.tf`, `local.profiles`):
     30 to 60 connections per install, before the migrate Job and the cron
     Job. **At 50 installs: 1,500 to 3,000. At 400 installs: 12,000 to
     24,000.** The first is over `db.m8g.xlarge`'s 1,700 at the maximum; the
     second is over RDS's default ceiling of 5,000 on any instance.
   - Changed since the prompt was written: production's `terraform.tfvars`
     (`deploy/aws/envs/eu-south-1-prod/terraform.tfvars`) lists one install,
     `trovato-rs` (`redis_db = 0`); the hosted network is added by the README's
     "A hosted network" steps (`deploy/aws/README.md`), with `redis_db = 1`.
     Its manifests are rendered in `deploy/aws/sites/network/`.
   - Not in the prompt, and as binding: each install has its own ACM
     certificate for its `hostnames` and its own rules on the one shared load
     balancer (`production-hosting.md` decision 15, "Host names and
     certificate"). ACM allows 10 names per certificate by default, 100 at
     most (https://docs.aws.amazon.com/acm/latest/userguide/acm-limits.html);
     an ALB takes 25 certificates and 100 rules by default, both adjustable,
     and 5 values per rule condition, not adjustable
     (https://docs.aws.amazon.com/elasticloadbalancing/latest/application/load-balancer-limits.html).
     **Today's way of routing a custom domain, a name in an install's
     `hostnames`, stops at a few hundred custom domains per region.**
   - Also binding: each hosted install runs a Kubernetes CronJob posting to
     its `/cron/<key>` every minute (`deploy/aws/kubernetes/site/85-cron.yaml`,
     `schedule: "* * * * *"`): 400 installs start 400 pods a minute.
3. **Every site is self contained; S28 to S31 build the move; BG64 and BG63
   are later.** True. `docs/design/hosted-tenancy.md`, "The self contained
   rule" and "Moving a site" (freeze, export, copy, import, enable, `moved`,
   delete); "Self contained part plan" rows S28 (freeze, thaw, moved, delete),
   S29 (export), S30 (import), S31 (a move between two installs in CI). None
   is built: the CLI's `trovato site` subcommands are `create`, `disable`,
   `domain`, `enable`, `member`, `plugin`, `role` (`crates/kernel/src/main.rs`,
   listed in `AGENTS.md`). The same section: "BG64 (capacity load test) waits
   on S31 and BG66b. BG63 (a site on its own database) stays after 1.0".
   Changed: the prompt's "256 is a placeholder today" is not in the
   repository; no file names a number of sites per install. This design uses
   250 and 2,000 as the two ends.
4. **Nothing records, routes, creates or upgrades at fleet scale.** True.
   - Which install holds a site: only each install's own `tenant` and
     `tenant_domain` tables (`crates/kernel/src/middleware/tenant.rs`,
     `TenantDirectory`, built from `tenant_domain`; an unknown host answers
     `404`).
   - Routing: a Cloudflare record per host name or wildcard, then the ALB's
     host rules per install (`deploy/aws/README.md`, "A hosted network", step
     7).
   - Creating an install: a line in `terraform.tfvars`, `tofu apply`, then
     `deploy/aws/scripts/add-site.sh` (`production-hosting.md` decision 15).
   - Upgrading: `deploy/aws/scripts/deploy.sh <site> <image@digest>` and
     `rollback.sh` act on one install. `docs/deployment/upgrades.md` and
     `docs/design/upgrades-and-probes.md` cover one install (the migrate Job,
     probes, drain, expand then contract).
   - Custom domains: added by a network administrator only
     (`hosted-tenancy.md`, "`tenant_domain` table and domain management",
     `tenant_service::add_domain`); certificates by an on demand TLS proxy
     asking `GET /_tenant/domain-allowed` (`DOMAIN_CHECK_SECRET`,
     `crates/kernel/src/config.rs`), outside the kernel.

## Survey: how large multi tenant hosts place, route and move tenants

Every claim below carries the page it was read from, fetched on 2026-12-15.
What a page did not say is marked unverified.

**Shopify: pods, a routing table, a shop mover.** A pod is "a set of shops
that live on a fully isolated set of datastores"; app servers, job workers and
load balancers are shared, and each talks to one pod at a time. Sorting Hat,
in the load balancers, matches each request to its pod and adds a header the
app reads to pick its datastore
(https://shopify.engineering/a-pods-architecture-to-allow-shopify-to-scale).
Sorting Hat is a Lua module on OpenResty that "looks up the host in the
routing table" (https://www.infoq.com/presentations/shopify-architecture-flash-sale),
and routing rules live as JSON in a control plane
(https://shopify.engineering/dynamically-route-storefront-traffic). A shop
moves between shards with Ghostferry: the shop's rows are copied, its binlog
tailed, writes blocked for seconds at cutover, then "the routing table",
kept in "a separate unsharded database", is updated; shops are balanced on
historical use, not shop count, which brought the spread between the least
and most used shards from "almost four times" to "closer to two times"
(https://shopify.engineering/mysql-database-shard-balancing-terabyte-scale,
https://github.com/Shopify/ghostferry). The talk gives under 10 seconds of
downtime for most moves, under 20 for large ones. *What it would cost us:*
an online copy with change tailing needs logical replication per site, far
beyond S29's export of a frozen site. *What we take:* the routing table in
its own small database, outside every pod (decision 1); a router at the
front door that looks the host up (decision 2); balancing on measured use,
not site count (decision 4). We accept a read only window of minutes where
Shopify has seconds.

**WordPress.com: a primary data centre per site, chosen once.** Sites live in
one of four primary data centres (Burbank, Dallas, Washington, Amsterdam),
are "copied in real time to a second data center in a different region" and
served from it if the primary fails; the primary cannot be changed once
chosen (https://wordpress.com/support/choose-your-sites-primary-data-center/,
https://wordpress.com/blog/2022/12/16/maximize-your-sites-performance-by-choosing-your-primary-data-center/).
In 2010 it held about 10^8 sites on 10^2 master servers, each holding
10^3 databases (paraphrased)
(https://lists.wordpress.org/pipermail/wp-hackers/2010-May/031913.html); in
2011 24 million sites on more than 550 MySQL servers (paraphrased)
(https://barry.blog/2011/07/20/hyperdb-lag-detection/). HyperDB places
tables in databases by callbacks and fails over between hosts that hold the
same data (https://wordpress.org/plugins/hyperdb/). How the edge routes a
site to its shard is unverified. *What it would cost us:* continuous
replication of every site to a second region doubles the database bill.
*What we take:* many sites per database server, about a thousand per
database there, is a proven shape (our 250 to 2,000 per install sits on
both sides of it); a region chosen at creation; cross region copies of
backups (which `production-hosting.md` already has) rather than live
replicas.

**Ghost(Pro): one stack, no sharding.** Ghost(Pro) runs "the same stack" as
self hosting, and Ghost says "Clustering or sharding is not supported"; it
scales with a CDN in front of one instance (https://docs.ghost.org/hosting).
A 2016 post describes cache servers that direct each request to the right
site, in front of an app server pool and one MySQL cluster of about 500 GB
for tens of thousands of sites (paraphrased)
(https://ghost.org/changelog/migrating-to-digitalocean/); whether each site
is its own process today is unverified. Custom domains are a CNAME to the
site's `ghost.io` name, with automatic certificates
(https://ghost.org/help/using-custom-domains/). *What it would cost us:* a
process per site at 100,000 sites is 100,000 processes, which is why the
install holds many. *What we take:* a cache tier that knows which backend
holds a site, which is the router; and a CNAME to one of our names as the
whole of the customer's DNS work.

**Substack and Medium: not documented.** Substack charges "a one-time $50
fee per publication" for a custom domain
(https://on.substack.com/p/new-add-a-custom-domain-to-your-substack); its
CNAME target, `target.substack-custom-domains.com`, is reported by a third
party only
(https://lists.dns-oarc.net/pipermail/dns-operations/attachments/20241022/b4f03978/attachment.html).
Neither publishes how it places or moves publications; Medium's help pages
refused the fetch, so everything about Medium is unverified. *What we take:*
one CNAME target for every custom domain, as Substack's appears to be.

**Cloudflare for SaaS: custom hostnames.** A custom hostname is ready when
both its ownership and its certificate validation are active and its DNS
points at the SaaS target; with HTTP validation the customer adds one CNAME
"and Cloudflare will take care of the rest"
(https://developers.cloudflare.com/cloudflare-for-platforms/cloudflare-for-saas/domain-support/hostname-validation/,
https://developers.cloudflare.com/cloudflare-for-platforms/cloudflare-for-saas/security/certificate-management/issue-and-validate/validate-certificates/http/).
100 hostnames are included, then $0.10 per additional hostname on Free, Pro
and Business (https://developers.cloudflare.com/cloudflare-for-platforms/cloudflare-for-saas/plans/);
that the $0.10 is per month is unverified on the current pages. Since
2025-05-27 a custom origin per hostname is offered on every plan, no longer
Enterprise only, and the non-Enterprise ceiling is 50,000 hostnames
(https://developers.cloudflare.com/changelog/2025-05-19-paygo-updates/);
"SNI Rewrite for Custom Origin" is Enterprise only (plans page). Pending
hostnames count against the quota
(https://developers.cloudflare.com/cloudflare-for-platforms/cloudflare-for-saas/quotas-and-billing/).
The API allows 1,200 requests per 5 minutes per user or token
(https://developers.cloudflare.com/fundamentals/api/reference/limits/). In
the control plane outage of 2023-11-02 "traffic through our network was not
impacted" while configuration changes failed
(https://blog.cloudflare.com/post-mortem-on-cloudflare-control-plane-and-analytics-outage/);
that existing hostnames keep serving through an API outage is inferred from
that incident, not promised. *What it would cost us:* at 10,000 custom
domains about $990 a month; at 110,000 hostnames (every site) about $11,000
and over the 50,000 ceiling. *What we take:* custom hostnames for custom
domains only, all to one fallback origin; never one per subdomain
(decision 2).

**Fly.io: a router app and replay.** Each custom domain is a certificate on
the app (`fly certs add`), issued by TLS-ALPN, HTTP-01 or DNS-01, $0.10 a
month per single hostname after 10 free; the app maps the `Host` header to
the customer itself (https://docs.fly.io/networking/custom-domain,
https://docs.fly.io/about/pricing). A router app can answer `fly-replay`
to have Fly's proxy replay the request to another app, instance or region,
with replay decisions cachable for at least 10 seconds
(https://docs.fly.io/networking/dynamic-request-routing). *What it would cost
us:* moving off AWS. *What we take:* the shape: one edge, one small router
that knows where each tenant lives and forwards, the backends unaware of
the routing; and forwarding across regions from that router rather than
from DNS.

**What the survey settles.** Of the hosts that document it, each keeps a
routing table outside the tenants' databases and looks the host up at a
proxy it runs (Shopify's Sorting Hat, Ghost's cache servers in 2016, Fly's
replay), and Shopify moves tenants by updating that table, not DNS.
WordPress.com's edge routing, and Substack's and Medium's placement, are not
documented, so nothing here rests on them. Shopify's moves are routine (its
pods "move on a daily basis",
https://shopify.engineering/a-pods-architecture-to-allow-shopify-to-scale)
and balanced on measured use. Custom domains are a CNAME to one target and a
certificate the edge issues (Ghost, Cloudflare for SaaS, Fly.io).

## Decisions

### 1. The registry

**Choice.** One small Postgres database, `fleet`, on its own RDS instance in
the home region (Milan), outside every install and every cell. It holds:

| Table | One row per | Key columns |
|---|---|---|
| `region` | AWS region in use | name, front door host name, state |
| `cell` | RDS instance plus Valkey group | region, instance id, Valkey group id, the Redis databases it allows, connection budget, state (`open`, `full`, `draining`, `retired`) |
| `install` | Trovato deployment | cell, namespace, database name, `redis_db`, file prefix, kernel image digest, state (`creating`, `open`, `closed`, `draining`, `retired`), site limit |
| `site` | hosted site | site id (the install's `tenant.id`, kept on a move), machine name, install, state, state since, owner contact for notices, billing account reference (opaque, BG5's) |
| `host` | host name | host name (normalised as `tenant_domain.hostname` is), site, kind (`base` subdomain or `custom`), Cloudflare custom hostname id and status |
| `move` | move, past or running | site, from, to, state, each step's start and end, who started it (`auto` or the operator) |
| `usage_day` | site and day | the per site numbers of decision 6 |
| `event` | change | who, what, when; append only |

Site states: `creating`, `active`, `frozen`, `moving`, `deleted`. `frozen` is
S28's read only window held on purpose (a support case, a restore); `moving`
is a move under way (frozen, plus a target); `deleted` is a tombstone kept 90
days with the erasure date, then the row goes. Whether a site is disabled for
billing or abuse is not a registry state: it is the install's
`tenant.status` (`hosted-tenancy.md`, "Disabling a site"), mirrored into the
registry by the reconciler, so the gate stays where serving is.

**Who writes it.** Only the fleet tool (`trovato-fleet`, decision 3), whether
the operator runs it or a scheduled job does. Installs never write the
registry and hold no credential for it: an install that cannot reach the
registry loses nothing. Billing (BG5) reads it through a view and asks the
fleet tool to create, suspend or delete; it writes nothing directly.

**How it stays true.** The install is the truth for what it holds; the
registry is the truth for where a site should be and where its hosts route.
A **reconciler** in the fleet tool runs every 5 minutes: it reads each
install's sites, states and domains (a read only `trovato site list --json`,
a new kernel command reading `tenant` and `tenant_domain` only, two indexed
queries whose cost grows with the install's site count, never with its
content), run by `kubectl exec` in a running pod of the install, so no pod
starts. At most 20 installs are read at once; a cycle that is still running
when the next is due skips it. At 400 installs and an exec of about a second
a cycle takes about 20 seconds; at 50, a few. Row and file counts are not
part of it: they come once a day with the usage numbers (decision 6). It
compares:

| Disagreement | Meaning | Action |
|---|---|---|
| Registry `active` on install A, A does not have it | a lost site or a half done delete | page in the morning digest; routing unchanged (A answers `404` for it) |
| A has a site the registry does not | a create that failed after the install step | mark it `orphan` in the digest; not routed; the operator adopts or deletes it |
| Host names differ | an admin added a domain on the install directly | the registry wins for routing; listed, fixed by `trovato-fleet site domain` |
| Registry `active` on A and on B | a move that crashed after import | routing stays on what the registry says; the move is resumed or rolled back by `trovato-fleet move resume` |
| Install unreachable | install down | no conclusion drawn; the install's own alerts cover it |

The reconciler never deletes on its own. It only reports, and it fixes the
registry's mirror fields (`tenant.status`, row counts).

**Alternatives rejected.**
- *A table inside the main install (the network's own database).* It would
  make one install special, put the registry inside one install's failure
  domain and blast radius, and couple the registry's version to that
  install's kernel version. Rejected.
- *No registry: ask every install.* Routing would need a fan out to 50 or 400
  installs per lookup or a merged map built from them; a down install would
  make its sites unroutable. Rejected: the map must exist without the
  installs answering.
- *Cloudflare's own records as the registry (KV or DNS).* No transactions, no
  move journal, and a vendor outage would leave nothing to rebuild from. It is
  a published copy of the registry (decision 2), not the registry.
- *Consul or etcd.* Another clustered system to run; Postgres is already run,
  backed up and restored by the same drills.

**Size.** At 100,000 sites: 100,000 `site` rows, about 110,000 `host` rows
(decision 2 assumes 10% of sites add a custom domain), 36.5 million
`usage_day` rows a year (kept 13 months, partitioned by month, about 10 GB).
`db.t4g.small`, single AZ, 20 GB `gp3`, point in time recovery 14 days and a
daily snapshot copied to Frankfurt like the cells': about $33 a month
(`production-hosting.md`, "Monthly cost", sleep column prices). Single AZ is
enough because it is not on the serving path. At 250 sites per install the
`install` table has 400 rows, at 2,000 it has 50; nothing else changes.

**If this is wrong.** If the registry is lost, the routes still serve
(decision 2) and every install still holds its sites. It is restored from its
own backup first (point in time recovery, 5 minute recovery point), which
brings back every registry only field: placement intent, billing references,
Cloudflare hostname ids, move state and tombstones. Only if the backups are
also lost is it rebuilt from outside (`trovato-fleet registry rebuild`):
sites, states and host names from the installs; Cloudflare hostname ids by
listing the zone's custom hostnames; billing references from BG5's own
records. What that cannot recover is named: tombstones (a deleted site has
no row anywhere; its erasure date is then the deletion's retention end), the
move journal (a site found on two installs is routed to the one whose copy
is not frozen, and the other is listed for the operator) and usage history. If the reconciler is wrong, it reports and does not act, so the
damage is a wrong digest line.

### 2. Routing

**Choice: Cloudflare sends every site's traffic to one front door per region;
a router there maps the host name to its install.**

- Subdomains of the base domain: one proxied wildcard record `*.trovato.site`
  (today's, `deploy/aws/README.md` "A hosted network", step 7), pointing at
  the region's front door. No record per site.
- Custom domains: one **Cloudflare for SaaS custom hostname** per domain, all
  with the zone's one fallback origin, the home region's front door. The
  customer points a CNAME at `cname.trovato.site`; Cloudflare issues and
  renews the edge certificate. A CNAME to that shared target proves nothing
  about who asked for the name, so a domain is proved first: the fleet gives
  the requesting site a fresh random token for that host name, the owner
  publishes it as a TXT record at `_trovato.<host>`, and only when the fleet
  reads it does it create the custom hostname. A token is bound to one site
  and one host name, expires in 7 days, and is never reused: a domain freed by
  a deleted site, or held by another site, needs a fresh proof by the new
  requester, and a name already active on another site is refused until that
  site removes it. Because the Cloudflare hostname is created only after the
  proof, pending requests take no Cloudflare quota. Limits: 5 custom domains
  a site, 2 unproved requests a site at once, and new requests refused fleet
  wide past 80% of the plan's hostname ceiling (50,000 below Enterprise),
  which the digest reports from 60%. A created hostname not active in 7 days
  is deleted.
- The front door is the region's ALB, with one default rule to the **router**:
  a Deployment of HAProxy (3 replicas, one per zone) whose host map is the
  registry's routes. The router forwards with the request's `Host` unchanged
  to the install's in-cluster Service, so the kernel's host resolution
  (`TenantResolution::Host`) is untouched.
- The map is published by the fleet tool as one versioned object in S3
  (`fleet/routes/<n>.map` and a `current` pointer, replicated to each region).
  Each router pod polls it every 10 seconds, checks its checksum and count,
  and loads it through HAProxy's runtime API without a restart. A map with
  more than 1% fewer hosts than the one it replaces is refused by the
  publisher without an explicit flag, and refused again by the routers
  (morning alert), so one bad publish cannot unroute the fleet.
- The map is two tables: host name to site, and site to `(region,
  install)`. HAProxy looks up both. A move flips the site's one line in the
  second table, so every host name of the site (its subdomain and its custom
  domains) moves at once. **No DNS changes on a move**: the host's Cloudflare
  record or custom hostname still points at the same front door, so the move
  is live in under 30 seconds (publish, poll, load).
- A second region: every router holds the whole fleet's map, entries naming
  `(region, install)`. A request for a site in another region is forwarded to
  that region's front door with a hop header (`X-Trovato-Hop`, stripped from
  every request arriving from Cloudflare). A router that receives a forwarded
  request never forwards it again: it serves it if its own map puts the site
  in its region, and otherwise answers `503` with `Retry-After: 5`. So two
  regions holding different map versions during a cross region move cost a
  few seconds of 503s, never a loop. Cloudflare's wildcard and fallback origin then
  point at a Cloudflare load balancer (price unverified, checked in part
  F23) with both front doors as a failover pool, so either region's routers can take all traffic and forward it.

**Three alternatives and the choice, compared at 100,000 sites plus 10,000
custom domains:**

Traffic assumption for the per request lines: 30,000 edge requests per site a
month, 3 billion at 100,000 sites (an assumption; Cloudflare analytics replace
it).

| | A. A Cloudflare record per host | B. A SaaS custom hostname per host, custom origin per hostname | C. An edge Worker reading a KV map | **Chosen: wildcard plus SaaS for custom domains, router at the origin** |
|---|---|---|---|---|
| Fits 100,000 subdomains | no: 3,500 records per zone on Pro and Business, 200 or 1,000 on Free (https://developers.cloudflare.com/dns/manage-dns-records/); Enterprise only | no: 50,000 hostnames at most below Enterprise (https://developers.cloudflare.com/changelog/2025-05-19-paygo-updates/) | yes | yes: one wildcard record |
| Custom domains | not at all: they are not in our zone, so they need SaaS anyway | yes | yes, with SaaS custom hostnames whose traffic the Worker's `*/*` route takes (https://developers.cloudflare.com/cloudflare-for-platforms/cloudflare-for-saas/start/advanced-settings/worker-as-origin/) | yes: SaaS custom hostnames to the fallback origin |
| Cost a month at 100,000 sites and 10,000 custom domains | Enterprise contract (price unverified) | about $11,000 in hostnames ($0.10 each after 100; monthly unverified), and over the cap | Workers $5 plus $0.30 per million requests after 10 million (https://developers.cloudflare.com/workers/platform/pricing/): about $900; KV reads $0.50 per million after 10 million (https://developers.cloudflare.com/kv/platform/pricing/): about $1,500; plus $990 in custom hostnames: **about $3,400** | **about $990** in custom hostnames; the router runs on nodes already paid for (decision 8) |
| API calls | 100,000 creates, one per move; at 1,200 per 5 minutes (https://developers.cloudflare.com/fundamentals/api/reference/limits/) a full rebuild takes 7 hours | the same, plus one per move | one KV write per move (1 write a second per key, https://developers.cloudflare.com/kv/platform/limits/) | one per custom domain added or removed; none per move |
| A move goes live | a record change, seconds at the edge (unverified) | an origin change, unverified | up to 60 seconds or more (KV is eventually consistent, https://developers.cloudflare.com/kv/concepts/how-kv-works/) | under 30 seconds (publish, a 10 second poll, a load) |
| The install sees the site's `Host` | yes | yes for a custom domain's own name; SNI rewrite for a custom origin is Enterprise only (https://developers.cloudflare.com/cloudflare-for-platforms/cloudflare-for-saas/plans/) | only within our zone: `cf.resolveOverride` keeps the `Host` while choosing the origin only when both names are in the zone (https://developers.cloudflare.com/workers/runtime-apis/request/); for a custom domain the install would have to trust a forwarded host header, which `TenantResolution::Host` refuses by design (`crates/kernel/src/middleware/tenant.rs`) | yes: the router forwards the `Host` unchanged |
| In the serving path | Cloudflare only | Cloudflare only | a Worker on every request, cache hits included, and KV | the router on cache misses and writes only |
| Control side down | records keep serving | hostnames keep serving | the Worker keeps the last values it cached; a cold edge location reads KV, which must be up | the routers keep the last map in memory |
| Second region | a record per host names its region | an origin per hostname names its region | the map names the region | every router holds the whole map and forwards across regions |

**Why the chosen one.** It is the only option that fits 100,000 subdomains on
a non-Enterprise plan, costs nothing per request, keeps a site's routing
change inside our own map, and needs no DNS or Cloudflare call on a move.
What it adds is one thing we run in the serving path, the router, which is
why it has three replicas, no dependency on the registry, and its own page.
Option C is the named fallback if the router proves hard to run, for
subdomains at least: the same map, published to KV instead of S3, at about
$2,400 a month more, with the custom domain problem in its `Host` row still
to solve.

**What serves while the control side is down.** Registry down: routers keep
the last map; nothing changes. S3 down: routers keep the map in memory; a
router pod that restarts during an S3 outage does not become ready (it has no
map), and the PodDisruptionBudget keeps the others serving. Cloudflare's API
down: custom hostnames already active keep serving; new custom domains wait.
Router pods down: every cache miss and every write in the region fails: this
is the router's own page (decision 9).

**At both install sizes.** The map has 110,000 lines either way (about 6 MB,
held in memory by each router pod). At 250 sites per install it names 400
backends, at 2,000 it names 50; HAProxy holds either. Moves change map lines
at most a few hundred times a day either way.

**Changes this makes.** Installs stop listing host names in `hostnames`: the
ACM certificate becomes one per region (`*.trovato.site`, the front door's
name, `trovato.site`), so the ACM and ALB caps above no longer apply. Each
install's network policy admits the router's pods instead of the load
balancer's subnets, and `TRUSTED_PROXIES` adds the router's pod range; the
router appends `X-Forwarded-For`, so per IP rate limits keep the reader's
address.

**If this is wrong.** If HAProxy cannot load a 110,000 line map quickly
enough, or looks it up too slowly (both unverified, measured in part F7), the map is split per region and
the cross region entries become one line per region. If Cloudflare's origin
TLS for custom hostnames does not verify against the front door's
certificate (unverified: SNI on the fallback origin connection is to be
proved in scratch before the first custom domain), the front door adds a
Cloudflare Origin CA certificate for the fallback origin's name.

### 3. Installs as cattle

**Choice.** An install is made from a template by one command and destroyed
by one command, never by editing `terraform.tfvars`:

```sh
trovato-fleet install create --cell milan-2      # name chosen: i0042
trovato-fleet install drain  i0042               # closed to placement, every site moved off
trovato-fleet install retire i0042               # final snapshot, then everything of it removed
```

`create` takes about 15 minutes, unattended: it allocates the Redis database
number and the file prefix in the registry, applies the install's own small
OpenTofu root (its secrets, its Pod Identity role scoped to its prefix, about
15 resources, state key `installs/<name>`), runs `create-site.sql` for its
database and roles, renders and applies the namespace from
`deploy/aws/kubernetes/site/`, runs the migrate Job and `trovato install`, and
marks the install `open`. `drain` closes it and queues moves (decision 4) at
the rate limits; `retire` refuses until the install holds no site, takes a
final snapshot, drops the database and roles, removes the prefix after 30
days, destroys the state and marks it `retired`.

**What is shared, and what is per install:**

| Unit | Shared by | Added when |
|---|---|---|
| EKS cluster, nodes, ALB front door, router, NAT, KMS keys, log archive | every install in a region | a new region; a second cluster in a region only if a cluster quota is reached (100 clusters per region, https://docs.aws.amazon.com/general/latest/gr/eks.html; nodes and pods are the real ceiling, measured by BG64) |
| One kernel image in one ECR repository | every install in the fleet | never: one image, one version at a time (decision 5) |
| Cell: one RDS instance and one Valkey group | the installs placed on it | its database CPU, memory or connections pass 60%, or its Valkey memory passes 60% |
| Bucket | every install in a cell, one prefix each | with the cell |
| Database, roles, Redis database, file prefix, namespace, Pod Identity role, secrets | one install | with the install |

The per install ECR repository and GitHub push role of today (decision 15 of
`production-hosting.md`) are for installs that run their own code; fleet
installs all run the release image, so they share one.

**The caps, and how each is lifted.**

| Cap | Where | At 250 per install (400 installs) | At 2,000 per install (50 installs) | Lifted by |
|---|---|---|---|---|
| 16 Redis databases per Valkey group | `modules/install` validation; ElastiCache default `databases` | needs 25 groups as is | needs 4 groups as is | set `databases` to 1,024 in the cell's parameter group at creation (modifiable, 1 to 10,000) and widen the validation; one group per cell |
| RDS connections | `max_connections`, 5,000 ceiling by default | 400 installs × 2 to 6 pods × 10 = 8,000 to 24,000 | 50 × 4 to 12 pods × 10 = 2,000 to 6,000 | PgBouncer per cell in transaction mode (as `production-hosting.md` decision 3 already names), each pod's main pool through it, once the kernel keeps its session bound work on a small direct pool (below); and more cells |
| RDS instances per region | 40, adjustable (https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/CHAP_Limits.html) | 10 cells plus the registry | 10 cells plus the registry | not reached |
| ElastiCache nodes per region | 300, adjustable (https://docs.aws.amazon.com/general/latest/gr/elasticache-service.html) | 20 nodes | 20 nodes | not reached |
| ACM names per certificate, ALB certificates and rules | see "What `main` does today" | gone | gone | decision 2: one certificate, one rule |
| SES identities | 10,000 per region, adjustable (https://docs.aws.amazon.com/ses/latest/dg/quotas.html) | a custom domain that sends its own mail takes one | same | a quota raise; until then sites send from the network's identity |
| Minute cron | a CronJob per install | 400 pod starts a minute | 50 a minute | one cron caller Deployment per region posting to every install's `/cron/<key>` each minute, concurrently (part F12) |

**Cell size.** `production-hosting.md`'s growth column sizes one
`db.m8g.xlarge` for about ten thousand sites; that is an assumption, not a
measurement, and this design uses it until BG64 replaces it: **one cell per
10,000 sites**, so 2 cells at 15,000 and 10 at 100,000, at either install
size. At 250 per install a cell holds 40 installs (40 databases, 40 Redis
databases, 40 × 2 pods × 10 = 800 connections at rest and up to 2,400 at
6 pods each, so PgBouncer is mandatory); at 2,000 per install it holds 5,
20 to 60 pods, 200 to 600 connections, under the 60% line of about 1,020
(about 100 pods, as `production-hosting.md` decision 3 says), so no pooler.

**What transaction pooling breaks, and the answer.** A transaction pooler
gives successive transactions any server session, so anything that holds a
session across statements breaks behind it. The kernel has three: the field
index build's session advisory locks (`crates/kernel/src/gather/field_index.rs`,
`LOCK_SQL`, `DDL_TRY_LOCK_SQL` and the lock taken with key 208), and the
`PgListener`s of the timer worker (`crates/kernel/src/timer/mod.rs`) and the
import worker (`crates/kernel/src/import/job.rs`, which also holds
`pg_advisory_lock_shared`); `trovato migrate`'s lock (`crates/kernel/src/migrate.rs`)
already connects directly. So the kernel first gains a second, small pool
(`DATABASE_SESSION_URL`, 2 connections a pod, straight to RDS) that every
session bound path uses, with a test that fails when a session advisory lock
or a listener is taken on the main pool (part F11a); only then does the main
pool go through PgBouncer (F11). At 250 per install that is 40 × 6 × 2 = 480
direct connections a cell at most, inside the budget.

**Alternatives rejected.**
- *Keep installs in `terraform.tfvars`.* One state with 400 installs is a plan
  of thousands of resources, minutes long, where a typo plans to destroy an
  install. Rejected for the per install root.
- *An install per cell (one Trovato deployment per database instance).* That
  is the 2,000 end pushed further; the per install limit, not the instance,
  decides how many sites a deployment holds.
- *A Kubernetes operator with an `Install` custom resource.* The right shape
  at a much larger scale; for one person it is one more control loop to
  debug at night. A command that runs to the end and reports is simpler.

**If this is wrong.** If installs are not cheap to create (a step that needs
a console, a quota ticket), the fleet grows by hand and the operator's week
fills. Every step above is an API the fleet tool already calls; the one
console step today, turning on an opt in region, is per region.

### 4. Placement and rebalancing

**A new site** goes to an `open` install in the region the signup chooses
(today only Milan), chosen **round robin among open installs**, so a burst of
signups (or of abuse) spreads. An install is `open` until it reaches its fill
target (80% of the limit BG64 measures; 250 or 2,000 in this design) or any
BG64 signal passes its threshold, then `closed`. The
fleet keeps at least two open installs per region, and opens a new install
(`install create`) when open headroom falls below 14 days of the last 30
days' signups. At 250 per install that is a new install every 1 to 2 weeks
at 100 signups a week; at 2,000, every few months.

**When a site moves** (BG64's signals, named here, thresholds BG64's):

| Signal | Kept by | Means |
|---|---|---|
| The install's database time, p95 write latency or queue wait over its threshold | install metrics | the install is too full: move its largest sites out |
| One site's share of the install's database time or requests over its threshold (a hot site) | `usage_day` | the site is a noisy neighbour: move it to an emptier install |
| Storage of a site over its threshold | `usage_day` | the same |
| An install `draining` | registry | every site moves |
| A site asks for another region | registry | a cross region move |

**Who decides.** Both, by kind:
- **Automatic**: a site whose export is under 1 GB moving between two
  installs in the same region and on the same version, for a reason in the
  table's first three rows or a drain. These are the many.
- **The operator's yes**: a site over 1 GB, any cross region move, a site
  that has already moved automatically twice in the last 30 days (so a
  wrong signal cannot bounce a site between installs), and every move while
  a fleet upgrade is in progress. A site's first move, and a move after a
  quiet month, are automatic when the first rule holds. The morning digest lists the proposed
  moves with their reasons; `trovato-fleet move approve <ids>` runs them.

**Rate limits**, so a rebalance never overloads an install. They are
enforced where moves run (`trovato-fleet move`, part F13), so a drain, a
rebalance and an operator's own move all obey them:
- one move at a time per install as a target; as a source, one at a time,
  or up to 3 at once to 3 different targets while the install is draining;
- at most 20 moves an hour fleet wide, and only in the region's quiet hours
  (01:00 to 06:00 local) unless the operator runs them;
- a move waits while the source or target install burns its latency budget
  (decision 6) and stops before import if either install's write latency is
  over its threshold;
- the read only window is S28's freeze; a site whose window would pass 10
  minutes (estimated from its export size) is never automatic, and its owner
  is told the time beforehand.

**How fast an install drains.** A source moves its sites one after another
(three at once while draining), so the drain rate is set by how long one
move takes from freeze to the map flip, which S31 and BG64 will measure. With
an assumed 5 minutes a move, 5 quiet hours give 60 moves a night per stream,
180 with three: a 250 site install drains in 2 nights, a 2,000 site install
in 12. At 10 minutes a move, the longest an automatic move may take, it is 3
nights and 23. Latency pauses lengthen both, and the fleet wide cap of 20 an
hour applies only to rebalancing, not to a drain the operator started. That
is the clearest difference between the two ends: small installs drain in
days; a large one needs its drain planned weeks ahead.

**The cutover boundary.** A move commits when the map that sends the site to
the target is published. Before that, the source is frozen and the target
holds a disabled copy no request reaches: `move abort` deletes the target's
copy and thaws the source, losing nothing. After it, the target takes writes
and there is no abort: the only ways on are `move resume` (mark the source
`moved`, then delete it after the grace) or a new move back. The source keeps
its frozen copy until the grace ends (7 days) and is never thawed once the
map has flipped. If the fleet tool dies before the flip, the source would
stay frozen with nobody to thaw it, so S28's freeze takes a lease
(`trovato site freeze --lease 60m`): the install thaws the site by itself
when the lease runs out without a `moved`, and the fleet tool renews it while
the move runs. A map published after the lease ran out would send writes to
a stale copy, so the fleet tool checks the lease is live before it publishes
and aborts if not.

**Alternatives rejected.** *Fill first* (one install to its limit, then the
next) keeps installs few but puts every new site, and every new abuser,
together. *Least loaded* needs a load number per install that BG64 has not
defined; round robin among open installs is the same at launch and is
replaced by it when it exists. *Only on the operator's yes*: at 100,000 sites
with even 1% moving a month that is 1,000 approvals a month. *Only automatic*:
a cross region or large move is a customer visible window that a person
should choose.

**If this is wrong.** If moves are slower than estimated (BG64 and S31 will
tell), draining is slower and the fill target has to fall, which
needs more installs and raises the per install costs of decision 8.

### 5. Fleet upgrades

Kernel and plugin upgrades are one thing: the hosted plugins are in the
release image (`deploy/hosted/catalogue.toml`), so a plugin upgrade is an
image upgrade. Every install runs the same image digest except during a wave.

**The waves** (`trovato-fleet upgrade <image@digest>`), each wave runs
`deploy.sh`'s steps per install (the migrate Job, then the rollout), at most
10 installs at once:

| Wave | 250 per install (400 installs) | 2,000 per install (50 installs) | Soak before the next |
|---|---|---|---|
| 0. Canary | the canary install: the operator's own sites, the test sites of every theme and plugin, a synthetic write load | same | 24 hours |
| 1. One | 1 install | 1 install | 2 hours |
| 2. 5% | 20 installs | 3 installs | 2 hours |
| 3. 25% | 100 installs | 12 installs | 2 hours |
| 4. The rest | 279 installs | 34 installs | - |

At about 15 minutes per install and 10 at a time, wave 4 takes 7 hours at
400 installs and under 1 hour at 50. **The fleet runs two versions for at
most 72 hours** (canary soak, waves, one halted wave's investigation). The
limit is enforced: when it passes with the wave still incomplete, the fleet
tool rolls the upgraded installs back to the previous image (`rollback.sh`
per install, safe because every migration is expand only), unless the
operator extends it once by up to 72 hours (`upgrade extend`). It also
refuses a second, newer upgrade while one is open. The one case it cannot
bound is an incompatible release (below), which cannot roll back by image:
there the fleet runs two versions until the last install is done, and moves
wait that long. While two
versions run, moves between installs on different versions are refused
(`hosted-tenancy.md`, "Version rule"), so the rebalancer pauses.

**Probes that halt a wave** (the wave stops; installs already upgraded stay
upgraded unless the operator rolls back):
- a migrate Job failing, or a rollout not ready in 15 minutes (`deploy.sh`'s
  own checks);
- after the rollout, for 30 minutes, any upgraded install's 5xx rate or p95
  write latency worse than twice its own previous 7 days at the same hour;
- the write probe (`trovato_write_probe_ok`, `production-hosting.md` decision
  11, part 3 of BG16) at 0 on an upgraded install;
- the canary's synthetic checks failing (sign in, write, publish, a gather,
  a file upload, a custom domain).

**Rollback** is the previous image on the installs that took the new one
(`rollback.sh` per install), which works because every migration is expand
only (`upgrades-and-probes.md`, "The compatibility rule"). A release with an
**incompatible** migration cannot roll back by image: it runs as scheduled
downtime per install, announced a week ahead, in the quiet hours, 10
installs at a time at about 15 minutes each, so about 200 a night: 2 nights
for 400 installs at 250 per install, one night for 50 at 2,000: planned
inside the 72 hours, though not bounded by them (above). The fleet tool refuses to run it without `--incompatible`.

**Alternatives rejected.** *All at once*: one bad release takes every site.
*Blue and green per install*: doubles the pods for the length of a wave,
which `maxUnavailable: 0` rolling updates already avoid needing.
*Per install version pinning* (customers choose): the move rule needs one
version, and so does one person's testing.

**If this is wrong.** If a probe misses a regression that only shows under
real traffic for days, the whole fleet has it after 3 days; the rollback by
image is the remedy, and why expand then contract is kept strictly.

### 6. Observability and paging

**Page budget.** At most 2 pages a week, and at most 2 at night a month,
at 100,000 sites. That budget, divided by the units that can page, sets how
rarely each may page on its own:

| Unit that pages | Count at 250 per install | Count at 2,000 per install | Night pages a year each could have, if that kind took the whole budget of 24 |
|---|---|---|---|
| Install | 400 | 50 | 0.06 (one in 17 years) at 250; 0.5 at 2,000 |
| Cell | 10 | 10 | about 1 |
| Region (router, front door, cluster) | 1 | 1 | a few |

So **an install never pages on its own for anything that heals itself**, and
at 400 installs barely at all. What pages:

1. **Fleet**: writes failing across a region (the region's synthetic write
   probes through Cloudflare and at the front door failing from two places
   for 10 minutes), or fewer than 2 ready router pods in a region for 5
   minutes. A router that cannot poll the map store, or lags behind the
   published version for 10 minutes, is a morning item: it still routes on
   the map it has (decision 9).
2. **Cell**: the database instance unavailable 10 minutes, storage under 5%
   at its maximum, PgBouncer down; held back while the fleet page fires.
3. **Install**: writes failing on one install by the burn rate rule of
   `production-hosting.md` decision 11 (14.4 times over 1 hour, at least 20
   failed writes), held back while its cell or the fleet fires. One page per
   install, never one per site; three or more installs paging in 10 minutes
   become one fleet page.
4. Security (decision 11, rule 5 of `production-hosting.md`): unchanged.

Everything else is the morning digest: one email listing installs over their
thresholds, the reconciler's disagreements, proposed moves, failed moves,
halted waves, open installs' headroom, certificates and custom hostnames
pending.

**Metrics cardinality.** Install metrics are labelled by install, never by
site. With the pod label dropped (as today) an install is about 300 series:
120,000 at 400 installs, 15,000 at 50, against Grafana Cloud's free tier of
10,000 (`production-hosting.md` decision 11): Grafana Pro either way, with
the per install count of decision 8. Per site numbers are not series.

**Per site numbers** go to `usage_day`, written once a day per install by a
new kernel command (`trovato site usage --json --day`): requests served by the
origin, writes, database time (sampled from the per site statement counts
BG64 adds, unverified until it does), storage bytes (rows and files), mail
and messages sent, members. They drive billing (BG5 reads them), the hot site
signal (decision 4) and support lookups (decision 7). At 100,000 sites, one
row each a day.

**Alternatives rejected.** *A page per site* (an uptime check per site): at
100,000 sites any install fault is hundreds of pages, and Grafana's free
synthetic checks (100,000 runs a month, `production-hosting.md` decision 11)
cover 2 sites checked every minute. *Per site metric labels*: 100,000 sites
times even 10 series is a million series, priced far beyond the whole bill;
the per site numbers are rows, not series. *Paging on causes* (a pod
restart, a failover): they heal themselves, and at 400 installs their sum
alone would pass the budget.

**If this is wrong.** If installs page more often than the table allows, the
operator's nights go first; the fix is never per install tuning by hand but
raising what heals itself, or fewer, larger installs.

### 7. Operator toil

| Task | Today | In the fleet | Operator minutes |
|---|---|---|---|
| Create a site | `trovato site create` on the install | self service: signup (BG5, after 1.0) calls `trovato-fleet site create`; placement automatic | 0 |
| Custom domain | the operator runs `trovato site domain add` and edits Cloudflare | self service: the owner adds the domain on the site's admin; it is pending until the owner proves it with the TXT token and sets the CNAME (decision 2), the fleet creates the Cloudflare custom hostname and sees it active, then the fleet adds it on the install and in the map | 0; failures in the digest |
| Restore one site | none per site; point in time recovery of a whole database | `trovato-fleet site restore <site> --at <time>`, in stages, nothing destructive until the last: (1) restore the install's database at that time to a temporary instance and the site's files as they were then from the bucket's versions (`production-hosting.md` decision 10); (2) bring up a temporary install on them, running the fleet's current image and migrating the restored database forward, so the export is at today's version; it runs with no mail or message transport, no network egress but the database and the bucket, and S28's freeze with `--discard-outbound`, which drops queued jobs, timers and outboxes instead of running them, so nothing old is sent again; (3) export the site there (S29) and import it into another open install of the same version (S30), disabled, which checks every manifest rule before anything changes; (4) on the owner's written consent, freeze the live site and flip the map to the restored copy, as a move's cutover; the live copy stays frozen through the move grace, so a bad restore is undone by flipping back. Without consent the export is offered to the owner as a download | 15 per restore, about 1 hour unattended |
| Delete and erase | `trovato site disable`, then rows by hand | the owner deletes on the site's admin: disabled at once, 30 days to change their mind, then `site delete` (S28) runs by itself; backups age out with their retention (14 days of recovery, the snapshot retention), stated in the terms | 0 |
| Abuse takedown | by hand | a report form; `trovato-fleet site disable <site> --reason abuse` is one command; reports on a site already disabled close themselves | 5 per report |
| Support lookup | psql on the install | `trovato-fleet site show <host or name or owner email>`: install, state, version, usage, moves, custom domain status, a log link filtered by install and site | 2 per lookup |
| New install, retire install | tfvars, apply, scripts | decision 3, started by the fleet's headroom rule | 5 each |
| Upgrade | per install | decision 5 | 60 a week, more when a wave halts |

**Hours per week**, with every assumption stated so real rates can replace
them (rates per 1,000 sites a month: support questions reaching the operator
1, abuse reports 0.5, restores 0.1):

| | 15,000 sites | 100,000 sites |
|---|---|---|
| Support reaching the operator (10 min each) | 15 a month: 0.6 h | 100 a month: 3.9 h |
| Abuse (5 min each) | 7.5 a month: 0.1 h | 50 a month: 1 h |
| Restores (15 min each) | 1.5 a month: 0.1 h | 10 a month: 0.6 h |
| Morning digest and move approvals (15 min a day) | 1.75 h | 1.75 h |
| Pages (budget: 2 a week, 1 h each) | 1 h (fewer at this size) | 2 h |
| Fleet upgrade (weekly) | 1 h | 1.5 h |
| Installs created and retired | 0.1 h | 0.3 h at 250 per install; 0.1 h at 2,000 |
| Capacity, cost and security review | 1 h | 1.5 h |
| **Total** | **about 5.5 h** | **about 12.5 h** |

**Where the two ends differ.** Only the install lines: at 250 per install
the fleet creates an install about every 2 weeks and has 400 that can page
or halt a wave, so the installs line is 0.3 h and the pages line is at the
top of its budget; at 2,000 per install, one install every few months and 50
that can page, 0.1 h and well under budget. The support, abuse and restore
lines follow sites, not installs.

**Alternatives rejected.** *The operator does creates and custom domains by
hand* (today's way): at 100 signups a week and 10% adding a domain that is
2 to 3 hours a week of typing, and every mistake is a customer's outage.
*Restores by whole install* (point in time recovery of the database): rolls
back every other site on it. *Abuse handled only by automation* (phishing
lists, takedown on a report): a false report would take a customer's site
down with nobody deciding.

The total at 100,000 is inside one person's week with room for building.
Its largest line is support that reaches the operator: the rate of 1 per
1,000 sites a month assumes first line support (help pages, a forum, or a
paid helper) answers the rest, which this design does not provide.

### 8. Cost model

USD a month, Milan on demand prices from `production-hosting.md` ("Monthly
cost", its growth column for ten thousand sites, offer files of 2026-11-01).
Every input is an assumption BG64's numbers replace:

| Input | Value | From |
|---|---|---|
| Per 10,000 sites, cell | RDS `db.m8g.xlarge` Multi-AZ and 500 GB: 708; Valkey 2 × `cache.t4g.medium`: 84; backups and Frankfurt copies: 105; **897** | growth column |
| Per 10,000 sites, load | nodes 343, S3 and replica 120, egress 92, CloudTrail, GuardDuty and CloudWatch 80, NAT data 23, EFS 10; **668** | growth column (NAT data is growth less launch) |
| Per region, fixed | EKS 73, NAT 39, ALB 80, IPv4 15, ECR 1, log archive 5, shared KMS and secrets 10, GitHub 42, registry database 33, router and cron caller (one `m8g.large`) 86, Grafana Cloud Pro 50 (est.); **434** | growth column; registry from decision 1 |
| Per install | 2 idle pods at 250m CPU and 384 MiB (`deploy/aws/kubernetes/site/50-deployment.yaml` requests), about 3.5 installs per `m8g.large` at $86: 24.5; 5 secrets at $0.40: 2; Grafana series est. 2; **about 28.5** | node price from the growth column |
| Cloudflare | custom hostnames only, 10% of sites with a custom domain: (hostnames − 100) × $0.10; the zone's plan (BG9) not counted | survey, decision 2 |

The per install line counts the idle minimum on top of the load line, which
double counts where installs are busy; it is kept because it is the cost of
small installs being idle, which is the point at issue.

| | 15,000 sites, 250 per install | 15,000 sites, 2,000 per install | 100,000 sites, 250 per install | 100,000 sites, 2,000 per install |
|---|---|---|---|---|
| Installs | 60 | 8 | 400 | 50 |
| Cells (one per 10,000 sites) | 2: 1,794 | 2: 1,794 | 10: 8,970 | 10: 8,970 |
| Load | 1,002 | 1,002 | 6,680 | 6,680 |
| Region, fixed | 434 | 434 | 434 | 434 |
| Per install | 1,710 | 228 | 11,400 | 1,425 |
| Cloudflare custom hostnames | 1,500: 140 | 1,500: 140 | 10,000: 990 | 10,000: 990 |
| **Total a month** | **5,080** | **3,598** | **28,474** | **18,499** |
| **Per site a month** | **$0.34** | **$0.24** | **$0.28** | **$0.18** |

Two things the table shows. First, at small installs the idle minimum of each
install (two pods, secrets, series) is 34 to 40% of the bill: 400 installs
cost about $10,000 a month more than 50 for the same sites. That is the
strongest argument for large installs, if BG64 allows them. Second, cost per
site barely falls from 15,000 to 100,000 because nearly everything scales
with sites; the fixed region cost is 9 to 12% of it at 15,000. At $0.18 to $0.34 a
site, infrastructure is a small fraction of any plausible price; the
operator's hours (decision 7), not the bill, are the constraint.

**Alternatives rejected.** *Aurora I/O-Optimized for cells*: rejected for
now by `production-hosting.md` decision 3, and a cell's database is the
line it would raise. *A database instance per install*: 400 instances at 250
per install pass the 40 instance quota ten times and cost a minimum instance
each. *Hardware of our own* (the 37signals argument in
`production-hosting.md`'s survey): at $0.18 to $0.34 a site the bill is not
the constraint; the operator's hours are, and owned hardware adds hours.

**If this is wrong.** The cell line is a third to a half of the bill and rests on one
untested sentence (ten thousand sites per `db.m8g.xlarge`). If BG64 finds a
cell holds 5,000, the cost per site rises by about $0.09; if 20,000, it falls
by about $0.045. Reserved instances (about 30 to 40% off, `production-hosting.md`
"Monthly cost") are the first lever once the cell size is known.

### 9. Failure domains

| What fails | Sites affected at 250 per install | at 2,000 per install | What they see | Heals itself? | Page? |
|---|---|---|---|---|---|
| One install's pods | 250 | 2,000 | readers from Cloudflare's cache; writes fail | yes (Kubernetes restarts, rollout) | only past the burn rate, once |
| One install's database (bad migration, a hot site) | 250 | 2,000 | writes slow or fail | no | install page |
| One cell's RDS instance | 10,000 (40 installs) | 10,000 (5 installs) | failover 60 to 120 s; writes retry | yes (Multi-AZ) | only if not back in 10 minutes |
| One cell's Valkey | 10,000 | 10,000 | sign ins lost if both nodes go; cold cache | yes | morning |
| One region (cluster, front door, router) | all in the region | all in the region | readers from cache; writes fail | sometimes | fleet page |
| The router alone | all in the region | all in the region | cache misses and writes fail | yes, if a pod dies (3 replicas); no, if the map is bad (refused by count, decision 2) | fleet page |
| The registry | none | none | creates, moves, upgrades, new domains wait | no, but nothing breaks | morning |
| S3 holding the map | none until a router restarts | same | none | yes | morning |
| Cloudflare's API | none | none | new custom domains wait | yes | morning |
| Cloudflare's proxy | all | all | everything | not ours | status page only |
| The fleet tool mid move | the one site | the one site | its read only window lasts until resumed | no | morning (`move resume`) |

**What one person can sleep through:** a pod, a node, a database or Valkey
failover, the registry, the map's object store, Cloudflare's API, a failed
move, a halted wave. **What wakes them:** writes failing on an install past
the burn rate, a cell that did not fail over, a region's writes or router
failing.

**Where the two ends differ.** At 250 per install the blast radius of an
install's own fault is 250 sites, and a bad wave stops at 1 install, then
20; at 2,000 it is 2,000, and wave 2 is 3 installs, 6,000 sites. The cell, the
region and the router are the same size at either end.

**Alternatives rejected.** *A cell per install* (smallest database blast
radius): see decision 8's cost. *One region for everything forever*: one
region's outage would be every site's; the design keeps a second region
possible (decision 2) without building it. *Two routers per region in
different clusters*: the router's risk is a bad map, which two copies of
the same map share, so the guard is the map checks, not more routers.

**If this is wrong.** If a failure domain is larger than the table says (a
shared resource this design missed, as the Redis databases and the load
balancer's rules were missed before this recheck), one fault pages and
breaks more sites than the budget assumes. The fleet down drill (part F22)
and a yearly game day that stops a cell, a router pod and the registry in
scratch are where the table is tested, not trusted.

## What this does not build, and why

- **Signup, billing and pricing**: BG5. It reads `site`, `usage_day` and the
  states; it asks the fleet tool to create, suspend and delete.
- **A second region's build**: designed for (decisions 2 and 9), nothing
  applied.
- **A site on its own database**: BG63, after 1.0; the fleet treats it as an
  install of one site.
- **BG64's numbers**: every threshold above that says "BG64" waits on it; the
  cost model's inputs are assumptions until then.
- **First line support**: decision 7 assumes it exists.

## Parts

Every part is its own prompt and pull request, under 2 hours of agent work.
"Kernel" parts change `crates/kernel`; "fleet" parts live in a new crate
`crates/fleet` (the `trovato-fleet` binary: it is not a kernel feature, so it
is not in the kernel, `CONTRIBUTING.md` "Kernel minimality"); "infra" parts
change `deploy/aws/`.

| Part | Kind | Goal | Depends on | Waits on existing parts | Size |
|---|---|---|---|---|---|
| F1 | fleet | `crates/fleet` and the `trovato-fleet` binary: the registry schema of decision 1 (migrations), `region`, `cell`, `install` commands (`list`, `show`, `add` for an existing install), the `event` log | - | - | 1.5 h |
| F2 | kernel | `trovato site list --json` (sites, states, domains, row and file counts) and `trovato site usage --json --day` (decision 6's per site numbers that exist today; database time added when BG64's counts land) | - | - | 1.5 h |
| F3 | fleet | The reconciler: runs F2 as a Job per install, compares, writes the digest lines and mirror fields; `registry rebuild` from the installs | F1, F2 | - | 1.5 h |
| F4 | fleet | Site records and creation: `site create` (placement round robin among open installs, the install step as a Job running `trovato site create`), `site show` (support lookup), `site disable --reason`, the open and closed rule | F1 | - | 1.75 h |
| F5 | fleet | The route map: build from the registry, checksum, the 1% shrink guard, publish to S3 with a `current` pointer | F1 | - | 1 h |
| F6 | infra | The router: HAProxy Deployment (3 replicas, PDB), a map poller beside it loading through the runtime API, readiness only with a map; the ALB's default rule to it; install network policies and `TRUSTED_PROXIES` admitting it; one wildcard certificate per region | F5 | - | 1.75 h |
| F7 | infra | Proof of the router locally and in CI: two installs, a map flip moves a host with no restart, the map source down keeps serving, a shrunk map refused, the reader's IP reaching the kernel; HAProxy's load time for a 110,000 line map, and sustained lookups at the region's expected request rate while the map reloads, measured | F6 | - | 1.75 h |
| F8 | infra | The per install OpenTofu root (secrets, Pod Identity role scoped to the prefix, state key `installs/<name>`); the shared ECR repository and bucket per cell | - | - | 1.75 h |
| F9 | fleet | `install create`: allocate Redis database and prefix, apply F8's root, `create-site.sql`, render and apply, migrate, `trovato install`, mark open; idempotent rerun | F1, F8 | - | 1.75 h |
| F10 | infra | Cells: Valkey `databases` set to 1,024 at creation and the `redis_db` validation widened; a cell as a module (RDS instance, Valkey group, bucket) applied per cell | F8 | - | 1.5 h |
| F11a | kernel | `DATABASE_SESSION_URL`: a small direct pool for the session bound paths (field index advisory locks, the timer and import listeners, the import's shared lock), defaulting to the main pool when unset; a test that fails when a session advisory lock or `PgListener` uses the main pool | - | - | 1.5 h |
| F11 | infra | PgBouncer per cell in transaction mode with `max_prepared_statements`, installs' main pools through it, the session pool and `trovato migrate` direct; a connection budget check in CI; a proof that field index locks and timer notifications still work behind it | F10, F11a | - | 1.75 h |
| F12 | infra | One cron caller per region replacing the per install CronJob: each minute it starts a post to every install's `/cron/<key>` at once, up to 100 in flight, each with a 55 second timeout; an install whose previous post is still running is skipped that minute (as `concurrencyPolicy: Forbid` does today; the kernel's own cron lock stays the guard); a slow or unreachable install delays only itself; a test with one install that never answers | F6 | - | 1.5 h |
| F13 | fleet | `site move`: registry `moving`, S28 freeze with a lease, S29 export, copy of the prefix, S30 import, enable, the lease checked, map flip (the commit), S28 `moved`, delete after the grace; `move abort` before the flip, `move resume` after it; the rate limits of decision 4 enforced here for every move | F4, F5, F9, F25 | S28, S29, S30 (and S31 proving them) | 1.75 h |
| F14 | fleet | Rebalancing: proposals from BG64's signals, the automatic and operator's yes rules, `move approve`, the digest's move list | F3, F13 | BG64 | 1.5 h |
| F15 | fleet | `install drain` and `install retire` | F13 | S28 to S31 | 1.25 h |
| F16 | fleet | `upgrade <digest>`: canary, waves, probes that halt, `upgrade rollback`, the 72 hour limit and the `--incompatible` path | F1, F9 | BG16 part 3 (the write probe) | 1.75 h |
| F17 | infra | Alert rules by fleet, cell and install with the hold backs and the three installs rule; the morning digest's delivery; page counts against the budget | F3 | BG16 part 3 (alert rules) | 1.5 h |
| F18 | kernel | Self service custom domains on the kernel side: an owner adds a domain on the site's admin, it is stored pending with the CNAME to set; the install serves it only once the fleet marks it active | - | - | 1.75 h |
| F19 | fleet | Custom domains on the fleet side: the TXT ownership token bound to site and host name, the per site and fleet limits, create the Cloudflare custom hostname only after the proof, poll its status within the API limit, delete what is not active in 7 days, mark the domain active on the install and in the map, remove on delete; a written scratch procedure proving a real custom hostname reaches the front door under Full (strict) TLS through the fallback origin | F5, F18 | - | 1.75 h |
| F20 | fleet | `site restore --at`: database and files at the time, a temporary install with no egress and the current image, freeze with `--discard-outbound`, export, import into another install disabled, cut over on consent with the live copy kept through the grace, clean up | F9, F13, F25 | S29, S30 | 1.75 h |
| F21 | fleet | The site's end: owner deletion with 30 days' grace, then S28's `delete` by schedule; the registry tombstone and its 90 day removal | F4 | S28 | 1 h |
| F22 | infra | The fleet down drill: with the registry, S3 and the fleet tool stopped, every install keeps serving reads and writes, proved in CI; the registry's backup and restore drill | F7, F3 | - | 1.25 h |
| F23 | doc | The second region, designed to apply: the forwarding entries and hop rule, the Cloudflare failover pool (its price checked), the registry's home, an `envs/` for it; nothing applied | F7 | - | 1 h |
| F24 | infra | The registry's own RDS instance (single AZ, point in time recovery 14 days, a daily snapshot copied to Frankfurt), its security group admitting only the fleet tool's role, its credentials in Secrets Manager, its deletion protection | - | - | 1.25 h |
| F25 | kernel | Freeze options for the fleet: `trovato site freeze --lease <duration>` (the install thaws the site when the lease runs out without `moved`) and `--discard-outbound` (queued jobs, timers and outboxes dropped and listed instead of run) | - | S28 | 1.25 h |

**Size.** 26 parts (F1 to F25, and F11a), about 39 hours of agent work,
none over 1.75 hours.

**Order and parallel work.** F1, F2, F8, F11a, F18 and F24 can start now, in
parallel; F25 as soon as S28 lands.
After F1: F4 and F5 in parallel; F3 once F2 is in. F6 then F7 and F12 after
F5. F9 after F8; F10 then F11 after F8, beside F9. F16 and F17 once F9 and
F3 are in (and BG16 part 3 for the probes and rules). F19 after F18 and F5.
F11 waits on F11a. The moves (F13, F15, F20, F21) wait on S28 to S30 and F25 and are proved once S31
is; F14 waits on BG64. F22 and F23 come last. Everything up to F12, F16,
F17 and F19 is useful before any move exists: a fleet that creates installs
and sites, routes by map, upgrades in waves and pages well, where a full
install is closed rather than drained.

**What stays before 1.0 and after.** Nothing here changes the plugin
contract. BG63 (a site on its own database) is an install of one site to
this design and needs no fleet part of its own.
