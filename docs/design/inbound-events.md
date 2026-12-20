# Inbound events

A provider (Stripe, Mailgun, PayPal, a fediverse server) posts an event to
`https://<host>/_in/<endpoint id>` with no session and no CSRF token. The kernel
verifies it on the raw bytes, routes it to a tenant, and in one transaction
stores it once and queues a job to the owning plugin on that tenant. A routed
event is never acknowledged without a job. A duplicate is not queued again
while its job exists; once a job has run and been deleted, only part 2's `done`
state stops a redelivery from queueing it again. An unrouted event is stored
and acknowledged with no job.

This is part 1 (B484a): the route, two schemes and routing. Part 2 (B484b) is
what plugins and operators use on top of it.

## Endpoint

| Field | Meaning |
| - | - |
| `id` | 128 random bits, hex. The URL is the only secret an endpoint has beyond its scheme. |
| `plugin_name` | The plugin whose `tap_queue_worker` receives each event, on queue `inbound`. |
| `scheme`, `options` | The verification scheme and its JSON options. |
| `keep_headers` | At most 16 lowercase request header names stored with each event. Never `cookie`, `authorization` or `proxy-authorization`: refused at creation, and skipped again at intake. |
| `enabled` | A disabled endpoint answers exactly as an unknown one. |
| `tenant` or `rules` | Either one fixed tenant, or 1 to 8 ordered routing rules. Never both, never neither (a database check too). |

Endpoints are created through `trovato_kernel::inbound::endpoint::create`. The
CLI and plugin host calls are B484b's.

## Request

1. The body is read with a 1 MB cap (413 above it), before anything else.
2. The endpoint is loaded (404 when unknown or disabled).
3. The scheme verifies the exact bytes and returns the event id and a detail
   document (400 when it refuses; 503 when the operator's key variable is unset).
4. The routing rules run on the verified body.
5. One transaction inserts the event under `UNIQUE (endpoint_id, external_id)`
   and, for a routed event, the queue job (queue `inbound`, payload
   `{"event": <inbound_event.id>}`) on the resolved tenant, records the job id on
   the event, and commits. Nothing is written before verification passes.

| Answer | When |
| - | - |
| 200 | stored, duplicate, or unrouted |
| 400 | unsigned, bad signature, no usable event id, or a body a routing rule needs as JSON that is not JSON |
| 404 | unknown or disabled endpoint (same body), or any host but the network host in `host` mode with `NETWORK_HOST` set |
| 413 | body over 1 MB |
| 429 | rate limited (bucket `inbound`, 600 a minute per client address), or a `none` endpoint's queued cap |
| 503 | the database failed, a key variable is unset, or maintenance mode, so the provider retries |

A duplicate changes nothing and answers 200, except that a duplicate of an event
still `queued` whose job is gone (`job_id` names no `plugin_queue` row) gets one
new job in the same transaction. "Has a live job" is that `job_id` check; a
dead lettered job stays in `plugin_queue` and so counts as live. Until B484b
marks an event `done`, a job that ran and was deleted looks the same as a lost
one, so a redelivery after success would queue it again; the plugin that owns
the endpoint must be idempotent on the event row id until then.

A `none` endpoint over its queued cap answers 429 for a new event only: the
cap is checked inside the transaction, after taking a lock on the endpoint row,
so concurrent events cannot pass it, and a duplicate is still acknowledged and
may get its missing job back. `queued_cap` is at most 100,000. Unrouted events
are not counted; retention (B484b) bounds them, and until then the rate limit is
the only bound on a flood of unrouted bodies.

## Schemes

A scheme takes the endpoint, the request headers and the raw body, and returns
the verified event id and a detail JSON, or a refusal. Adding one is one more
entry in `inbound::scheme::SCHEMES`: the route, the tables and the transaction
do not change.

| Scheme | Status | Event id comes from |
| - | - | - |
| `none` | B484a | SHA-256 hex of the raw body, never anything the sender supplies. Capped at `queued_cap` events queued at once (default 1,000). |
| `hmac-sha256-header` | B484a | A dotted path (`event_id_path`) into the signed body. The signature is the hex HMAC-SHA-256 of the body in the named header (a `sha256=` prefix is accepted), compared in constant time, under the key in the environment variable `key_env`, which must match `^TROVATO_INBOUND_[A-Z0-9_]+$`. |
| `stripe-v1` | K3, with key references | body `id` |
| `paypal-v1` | later | body `id` |
| `http-signature` | later, fediverse | the activity `id` in the body; detail stores the parsed `keyId`, algorithm and covered headers |

The key is read from the environment per request and is never stored, logged or
returned. K3 moves it onto key references.

## Routing

Rules run in order on the verified JSON body; the first that resolves wins.
Paths are dot separated segments of `[A-Za-z0-9_]`, at most 8 deep, no array
indexes, checked at creation.

- `{"path": "data.object.metadata.trovato_tenant", "kind": "tenant"}`: the value
  is a tenant id, accepted only when that tenant exists and is active.
- `{"path": "account", "kind": "lookup"}`: the value is looked up in
  `inbound_route (endpoint_id, route_value, tenant_id)`, which the owning plugin
  maintains (a Connect account id, or a provider reference for events such as
  disputes that carry no metadata). The tenant must be active.

When no rule resolves, the event is stored `unrouted`, answered 200, and nothing
is queued. It is never given a default tenant. The rule that routed an event is
recorded in `routed_by`.

**A routed tenant is a claim.** A connected account can write any metadata it
likes, so the owning plugin checks the tenant again before acting, for example
that the event's Connect account belongs to that tenant.

## Threats

| Threat | Answer |
| - | - |
| Forged request | The scheme verifies the exact raw bytes before anything is written. A `none` endpoint is for senders that cannot sign, and is capped. |
| Replay | `(endpoint, event id)` is unique, and the id comes from the signed body or the body hash, so a replayed body is a duplicate. |
| Unsigned header chooses the id | No scheme reads an event id from a header. |
| Oversized body | 1 MB cap, read before verification. |
| Flood | The `inbound` rate limit bucket per client address, the `none` queued cap, and a cap count that scans at most `cap` index rows. |
| A connected account claims another tenant | Routing is a claim; the plugin checks it again. An unknown or disabled tenant falls to the next rule. |
| Key read from the environment | `key_env` must start `TROVATO_INBOUND_`, so no endpoint can read `DATABASE_URL`. |
| Credentials stored with an event | `cookie`, `authorization` and `proxy-authorization` are never kept. |
| A hosted site's host takes events | With `NETWORK_HOST` set in `host` resolution, `/_in/` answers 404 on any other host; otherwise it answers on any host. The path is exempt from host based tenant resolution, since the endpoint names the tenant. |

## Layers `/_in/` skips

Like `/_theme/`: redirects, the installation check, the required action gate,
language prefixes and session tracking. It sets no cookie. A configured site
URL alias is not redirected (a redirect turns the `POST` into a `GET`), and a
language prefixed address (`/it/_in/...`) answers 404, since the host and rate
limit checks read the address as asked. Maintenance mode is
not skipped: it answers 503, so the provider retries. The path is reserved, so
no redirect or alias can claim it.

## What B484b adds

Host calls so a plugin reads an event and maintains `inbound_route`; the `done`
and `dead` states; the sweep that gives a job to a `queued` event with none;
retention; an admin report; the CLI.

## What this part built

Migration `20261231003502_inbound_events.sql` (`inbound_endpoint`,
`inbound_event`, `inbound_route`); `crates/kernel/src/inbound/` (`endpoint`,
`scheme`, `route`, `intake`); `routes/inbound.rs`; `enqueue_for_tenant` beside
`insert_job` in `host/queue.rs`, which `push` and `enqueue` do not use; the
`inbound` rate limit bucket; the tenant exemption in `middleware/tenant.rs`.
Tests: `crates/kernel/tests/inbound_intake_test.rs` and unit tests beside the
schemes.
