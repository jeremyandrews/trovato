# Plugin Queue (v2)

The plugin queue lets a plugin enqueue work — typically from `tap_cron` — for
the kernel to process later by calling `tap_queue_worker` on the owning plugin.
Version 2 (P11d / decisions D-45..D-48) makes it a real work queue: attempts,
exponential backoff, priority, claim-locking, and a dead-letter tier.

This document is the contract for plugin authors and operators.

## Enqueuing work

Two host functions enqueue jobs. Both inject the calling plugin's name (a plugin
cannot enqueue under another plugin's identity) and feed the same server-side v2
semantics.

- **`queue_push(queue_name, payload)`** — the minimal, byte-identical form.
  Priority 0, no delay. Its ABI is frozen; existing callers are unaffected.

- **`queue_enqueue(queue_name, payload, opts)`** — the additive form (D-48). `opts`
  is a `QueueOptions`:

  ```rust
  use trovato_sdk::host::queue_enqueue;
  use trovato_sdk::types::QueueOptions;

  queue_enqueue(
      "my_import",
      &serde_json::json!({ "batch": 7 }),
      &QueueOptions { priority: 10, delay: 0 },  // higher priority drains first
  )?;
  ```

  - `priority` (i32, default 0): higher values are claimed first; ties break by
    insertion order (FIFO).
  - `delay` (seconds, default 0): defer the first attempt by this many seconds.

`payload` must be well-formed JSON. Error codes are documented in
[`plugin-error-codes.md`](plugin-error-codes.md#queue-api-errors).

## Declaring your worker and its concurrency

Implement two taps:

- `tap_queue_info` — declare the queue(s) you own and their worker concurrency:

  ```rust
  #[plugin_tap]
  fn tap_queue_info() -> serde_json::Value {
      serde_json::json!([{ "name": "my_import", "concurrency": 4 }])
  }
  ```

- `tap_queue_worker` — process one job. The kernel passes the job payload
  **directly** as the worker input (not wrapped):

  ```rust
  #[plugin_tap]
  fn tap_queue_worker(input: serde_json::Value) -> serde_json::Value {
      // ... do the work; return anything on success ...
      serde_json::json!({ "status": "ok" })
  }
  ```

**Concurrency (D-47).** `concurrency` is now honored — for the first time; in v1
it was only a codegen docstring and was never parsed. The kernel drains up to
that many jobs **in parallel** per plugin, **clamped to a kernel cap of 4**. A
plugin that declares nothing (or exports no `tap_queue_info`) drains at
concurrency 1.

## Sharing a queue with other plugins

A queue belongs to the plugin that declares it. To let named plugins push into
one, list them in `shared_with` in that queue's `tap_queue_info` entry:

```rust
serde_json::json!([{ "name": "notify", "concurrency": 2, "shared_with": ["ritrovo_cfp"] }])
```

A listed plugin pushes with `host::queue_push_to(owner, queue, &payload)`, which
needs `queue` in its `host_interfaces`. The default is deny: the kernel reads the
owner's declaration at the moment of the push and refuses with
`ERR_QUEUE_PUSH_REFUSED` (`-42`) when the owner is not loaded, does not declare
the queue, or does not list the caller. Nothing is stored for a refused push.
`push` and `enqueue` are unchanged and still reach only the caller's own queues.

The job is stored under the **owner's** name, so the owner's claim, concurrency,
retry and dead-lettering apply exactly as for its own jobs. The row records the
caller in `plugin_queue.sender`; the kernel writes it from the calling plugin's
identity and a guest cannot set it. A job with a sender reaches the owner's
`tap_queue_worker` wrapped:

```json
{ "sender": "ritrovo_cfp", "queue": "notify", "payload": { "...": "..." } }
```

A job without a sender, one the owner pushed itself, is the bare payload as
before. Check `sender` before trusting the payload's contents: the payload is
the sender's to write.

## Delivery guarantee: at-least-once — workers MUST be idempotent

> **The queue delivers each job _at least once_.** A job whose worker is
> mid-flight when its claimer crashes keeps its incremented attempt count and is
> retried once its claim lease expires. **Write idempotent workers.**

This is exactly the duplicate-row class the reference importer hit and had to
defend against — see `ritrovo_importer/migrations/002_dedup_conferences.sql`,
which deduplicates conferences by `field_source_id` precisely because a job may
be delivered more than once. Use upserts / natural keys / dedup guards; never
assume a job body runs exactly once.

### Telling the queue why

A worker exported with `#[plugin_tap_result]` can return an error string.
Use `QueueError::retry(reason)` for a temporary failure and
`QueueError::permanent(reason)` when another attempt cannot help.
If a retry reason matches the permanent JSON form, the helper prefixes it with `retry: ` to keep the job retryable.

```rust
use trovato_sdk::{QueueError, plugin_tap_result};
use serde_json::Value;

#[plugin_tap_result]
fn tap_queue_worker(job: Value) -> Result<(), String> {
    match deliver(&job) {
        Ok(()) => Ok(()),
        Err(410) => Err(QueueError::permanent("subscription is gone")),
        Err(status) => Err(QueueError::retry(format!("upstream said {status}"))),
    }
}
```

| Worker outcome | Queue action |
| --- | --- |
| Plain return (including `{"status":"error"}`) or `Ok` | Delete the job. |
| Trap or ordinary `Err` | Store the trap message or error string and retry with backoff. |
| `Err` containing `{"permanent":true,"reason":"..."}` | Dead letter immediately with the supplied reason. |
| Worker exceeds its CPU budget or wall clock ceiling | Dead letter immediately with the kernel diagnostic. |

The operator sees up to 1024 bytes of the reason, truncated at a character
boundary. The kernel replaces control characters except newline and tab.

## Retry, backoff, and dead-lettering

On a retryable failure the job is rescheduled with **exponential backoff**
(`60s * 2^(attempts-1)`, capped at 1 hour). Once `attempts` reaches
`max_attempts` (default 5) the job is moved to the **dead-letter** tier
(`status = 'dead'`) with its last error preserved. Consequences:

- **Nothing retries forever.** A permanently failing ("poison") job dead-letters
  instead of blocking its queue — the head-of-line stall of v1 is gone.
- **Fairness.** At most 100 jobs per plugin are processed per drain cycle, so one
  plugin flooding its queue cannot starve another.

## Cadence: when does the queue drain?

Two execution modes (the ratified hybrid, D-46). The default is unchanged from
v1.

- **Cron (default).** The queue is drained inside each cron run: the built-in
  scheduler's (every `cron_interval_secs`, default 300 seconds, B178), or one
  triggered by `POST /cron/{key}`. **The latency floor is the cron cadence.**
  No resident runner drains between runs. This is the default and the minimal
  deployment's contract.

- **Resident queue-runner (opt-in).** For sub-cron latency, enable a
  kernel-owned background task that drains on its own cadence. Once a server's
  runner is running, that server's cron drain **steps aside** (no
  double-draining); the runner owns draining. Claims use `FOR UPDATE SKIP
  LOCKED`, so even overlapping drainers never double-deliver beyond the
  at-least-once contract.

### Enabling the resident runner

In the admin, go to **Reports > Cron** (`/admin/reports/cron`). Under
**Resident queue runner**, tick **Run the resident queue runner**, set
**Queue runner cycle (seconds)** (from 1 to 3600; the default is 5), and press
**Save queue runner setting**. Saving needs the `administer site` permission;
someone with only `run cron` sees whether the runner is on, not the form.

For a scripted setup, the `trovato` command line saves the same setting
through the same code, and writes the same entry to the site log:

```bash
trovato queue-runner enable --poll-interval-secs 5
trovato queue-runner disable
trovato queue-runner show
```

`enable` without `--poll-interval-secs` keeps the saved cycle. The setting is
not part of `trovato config export`: whether a deployment runs a resident
runner is a choice about that deployment's servers, so a config set copied to
another site does not carry it.

**Runtime behavior:** the runner is **spawned at boot only when it is on**,
so the default deployment starts no scheduler. The runner and the cron drain
both re-read the setting each cycle, so **turning it off**, or changing the
cycle, takes effect at the runner's next pass without a restart (turned off,
the runner idles and cron resumes draining). **Turning it on**
takes effect when each server next starts, since that is when the runner task
is spawned. Until a server has restarted, its cron keeps draining the queue,
so switching the runner on never leaves queued jobs waiting for nobody. The
cron report says which state the server that answered is in; with several
servers behind a load balancer, each reports its own, so restart them all.

**Deployment note (ops runbook).** The resident runner needs a long-lived server
process; it participates in graceful shutdown (it drains-in-progress jobs finish,
then the loop exits on the shutdown signal). No new unit is required:

- **systemd:** the existing `trovato` service already runs the long-lived
  process; `SIGTERM` triggers graceful shutdown (bounded by `SHUTDOWN_TIMEOUT_SECS`).
  If the runner is enabled you can drop the external cron timer that pokes
  `/cron/{key}` (the runner owns draining), or keep it as a harmless fallback.
- **docker/compose:** the app container is the runner host; ensure `stop_grace_period`
  is at least `SHUTDOWN_TIMEOUT_SECS` so in-flight jobs finish on shutdown.

## Kernel-internal embed queue (P11f / D-51, D-52)

The kernel is itself a queue producer/consumer. Item save enqueues a **kernel
embed job** — under the reserved `plugin_name` `__kernel_embed` (a leading
underscore can never be a plugin machine name, so it never collides), queue name
`embed` — instead of embedding inline on the save path. A **native drain arm**
(`CronService::drain_embed_jobs`) claims and runs those rows: unlike a plugin
job it dispatches no `tap_queue_worker`, it embeds the item natively. It shares
the **same** `plugin_queue` table, the same `FOR UPDATE SKIP LOCKED` claim, the
same per-cycle fairness cap, and the same retry/backoff/dead-letter bookkeeping
as plugin jobs — embed jobs are first-class queue-v2 citizens. Its worker width
is fixed at the kernel concurrency ceiling (4); it has no `tap_queue_info`.

It drains on the **same cadence** as plugin queues (external cron by default;
the resident runner when enabled, above) and follows the same runner hand-off.

Enqueue is decoupled from live pgvector availability: the durable "this item
needs embedding" intent is recorded at save time; the drain decides what to do
with the backend it finds. If pgvector is unavailable when the job runs, the job
is a graceful no-op (the item stays `pending`; backfill re-embeds once a backend
exists) — it is never dead-lettered for a missing backend. (Note: wiring an
embedding provider *without* pgvector is a misconfiguration — the job will call
the provider and then discard the vector for lack of a store; install pgvector
or leave the embedding provider unset.)

### Embedding freshness contract (D-51)

Async embedding (D-51) deliberately reverses the old synchronous best-effort
embed. The contract:

- **Findable-by-text is immediate.** The `search_vector` `tsvector` is maintained
  by a DB trigger *inside the save transaction*, so full-text search sees an item
  the instant it is saved — never deferred.
- **Findable-by-similarity is eventual.** The semantic (`SemanticSimilarity`)
  index is populated by the embed job, so its freshness is **bounded by the drain
  cadence above** — up to your external-cron interval by default, or the resident
  runner's `poll_interval_secs` for sub-cron latency. Deployments that care about
  embed staleness should enable the resident runner.
- **Not-yet-embedded items degrade cleanly.** Semantic gather does not block on or
  error over an item whose embedding has not landed; it simply is not a
  similarity candidate until its job runs.
- **Coalescing.** Each embed job captures a content hash; if a newer save
  supersedes it before it runs, the stale job is skipped and the newest job
  embeds the latest content exactly once. Delivery is at-least-once, and the
  model-keyed `(item_id, field_name, model)` upsert makes a duplicate run
  idempotent.

### Observable per-item embedding state

`item_embed_status` records each item's embedding lifecycle — `pending`
(enqueued, not yet landed), `indexed` (embedding present for the current model),
or `failed` (the embed job dead-lettered, with the error preserved). This
replaces the old silently-swallowed embed failure. Admin surface:

- `GET  /admin/embed/status` — counts by state.
- `POST /admin/embed/backfill?limit=N` — enqueue embed jobs for up to `N` items
  missing an embedding for the active model (bounded batch). This is also the
  **model-change re-embed** trigger: after the embedding model changes, every
  item is a gap for the new model, so a backfill re-enqueues them. Old-model
  vectors are harmlessly retained (the similarity read path filters by the active
  model). Requires an admin session and `X-CSRF-Token`.

### Policy: async-by-default with per-type opt-out (D-51)

Async is the default for every content type. A type can opt out and keep the
synchronous best-effort embed on the save path: the save waits for the
embedding, and the item is normally a similarity candidate at once. If that
embed fails it is not retried; the item shows as `failed` until a backfill.
Either way, embedding only happens on a site with an embedding provider (set
under **Extend > AI providers**, `/admin/system/ai-providers`) and pgvector.

In the admin, go to **Configuration > Search settings** (`/admin/config/search`).
Below the search settings, the **Embedding** section lists every content type
under **Embed when saved**. Tick the types that should embed synchronously and
press **Save embedding setting**. It takes the `administer site` permission, as
the rest of the page does, and applies from the next save on, on every server.

For a scripted setup the same setting is the `embed_policy` variable: put a
file named `variable.embed_policy.yml` in the directory you pass to
`trovato config import <dir>`. `trovato config export` writes this file when the
setting is set. The names are content type machine names, the ones the form
shows in brackets:

```yaml
key: embed_policy
value:
  sync_types:
    - page
```

With no types ticked, or `sync_types: []` in the file, every type embeds
asynchronously; so does a site where the setting was never saved. Importing a
directory without the file leaves the saved setting as it is.

## Dead-letter queue (DLQ) observability

Dead-lettered jobs are inspectable and recoverable two ways.

**JSON API (`administer site`, and the `X-CSRF-Token` header on mutations):**

- `GET  /api/v1/queue/dlq` — a page (`data`, `total`, `page`, `per_page`;
  default 50, max 500) of dead jobs with reason, attempts, and last error,
  newest first.
- `POST /api/v1/queue/dlq/{id}/requeue` — reset a dead job to `ready`
  (attempts cleared) for another run.
- `POST /api/v1/queue/dlq/{id}/delete` — discard a dead job.

That JSON API is the whole surface: there is no separate SQL or CLI path, so an
operator inspecting or requeuing a dead job uses the same two endpoints a
dashboard would.

## Schema (kernel-internal)

`plugin_queue` v2 columns (added additively; existing v1 rows default to a ready,
un-attempted state and survive the migration):

| Column | Meaning |
|--------|---------|
| `attempts` / `max_attempts` | attempts made (incremented at claim) / dead-letter bound |
| `next_attempt_at` | earliest Unix time the job may be claimed (backoff / delay) |
| `priority` | higher drains first |
| `locked_until` | claim lease expiry (reclaimable after it passes) |
| `status` | `ready` \| `claimed` \| `done` (reserved) \| `dead` |
| `last_error` / `dead_reason` / `dead_at` | failure diagnostics for retries and the DLQ |

The schema is internal and not part of the frozen 1.0 contract; the **semantics**
above (at-least-once delivery, honored-bounded concurrency, the `enqueue` surface)
are (D-47, D-48).
