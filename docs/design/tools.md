# Tools: the registry, the invoker, and every surface that calls them (B419)

A later surface — the JSON API, MCP, the AI Assistant, the in site AI, the HTML
forms — is a way in. A **tool** is one named operation the kernel can run, no
matter which surface asked for it. This document is the one reference every
part of B419 builds from; parts after the first are marked **(planned)** below
and are not implemented yet.

## Words

- **Tool** — one named operation: a name, a description, an input and output
  schema, an effect, a permission, and a handler.
- **Registry** — holds every tool the running kernel knows about, built once at
  boot.
- **Invoker** — the only code that runs a tool's handler. Nothing else may.
- **Surface** — a way in: the JSON API, MCP, the AI Assistant, the in site AI,
  the HTML forms.
- **Principal** — who is calling.
- **Credential** — through what: a browser session, an API token, an OAuth
  token. **(planned, B419c)**

## 1. A tool is declared once

Tools live in `crates/kernel/src/tools/`, one `ToolDef` per operation,
registered in `crates/kernel/src/tools/ops/`.

- **`name`**: `[a-z][a-z0-9_]*`, at most 64 characters, prefixed by its owner
  (`item_create`, `category_list_tags`). Plugin tools (B419e, planned) will be
  `<plugin>_<action>`. Underscores, not dots, because Anthropic's tool name
  rule is `^[a-zA-Z0-9_-]{1,64}$`.
- **`title`** and **`description`**, the latter written for a model to read.
- **`input_schema`** and **`output_schema`**: both JSON Schema 2020-12 objects,
  both required, generated from Rust types with `schemars`. An input object
  defaults to `"additionalProperties": false`. A property the audit must not
  store carries `"x-sensitive": true` (see §5).
- **`effect`**: `Read`, `Write` or `Destructive` (a delete, or anything a
  person cannot undo from the UI). **`idempotent`**: a bool.
- **`permission`**: the site permission the caller must hold to see or call the
  tool. An object-level check (may this user edit this *item*) stays in the
  service the handler calls; a handler never queries the database itself for
  that decision.
- Handler: `execute(ctx, input) -> output`. Every `Write` or `Destructive` tool
  also carries `describe(ctx, input) -> Description { summary, details }`,
  which changes nothing and says what `execute` would do. The registry's
  `build()` refuses (returns `RegistryError::MissingDescribe`) a write or
  destructive tool with no `describe`.
- No per-surface opt-out. A registered tool exists on every surface, filtered
  only by the caller's rights.

See `crates/kernel/src/tools/registry.rs` (`ToolDef`, `ToolDefBuilder`,
`ToolRegistry`, `ToolRegistryBuilder`) and `crates/kernel/src/tools/ops/` for
the ten tools this part registers.

## 2. The invoker

`crates/kernel/src/tools/invoke.rs` exposes the one function that runs a tool:

```rust
tools::invoke(state, principal, channel, name, input, mode) -> Result<InvokeOutcome, ToolError>
```

In order:

1. Find the tool by name (`ToolError::NotFound`).
2. Validate `input` against the tool's full `input_schema` with the
   `jsonschema` crate (`ToolError::InvalidInput { pointer, message }`, the
   pointer being the JSON Pointer of the offending value).
3. Resolve the principal (the caller already built a `UserContext`; this step
   is where a stricter credential resolution plugs in later).
4. Check the permission (`ToolError::Unauthenticated` for an anonymous caller,
   `ToolError::Forbidden { permission }` otherwise).
5. Check the credential grant — **a hook that grants everything until B419c**
   (`tools::credential::grants_all`, always `true` in this part).
6. Apply the rate limit for the principal and the tool's effect
   (`RateLimiter::check_as`, bucket `tool_<effect>`).
7. Apply the AI token budget when the channel is an AI one
   (`AiTokenBudgetService::check_budget`, provider id `tool_calls`); exceeding
   it answers `ToolError::RateLimited`, the same as the rate limiter, since
   both are "too much, try later."
8. Apply the write policy — **a hook that executes directly until B419b**
   (`tools::write_policy::should_propose`, always `false` in this part, so
   every write runs immediately rather than becoming a stored proposal).
9. Run the handler, inside a task-local scope that marks the call as coming
   from the invoker (`tools::guard`). A handler called any other way refuses
   with `ToolError::Internal` — this is what stops a second code path from
   ever running a tool directly.
10. In debug builds and under `cfg(test)`, validate the output against
    `output_schema` (logged, never surfaced to the caller: a schema mismatch
    is the kernel's bug, not the caller's).
11. Write one `tool_invocation` audit row (§5).
12. Emit one `tracing` span (`tools.invoke`) naming the tool, the effect, the
    channel and the outcome.

`ToolError` is the one typed enum every surface maps once:
`NotFound`, `InvalidInput { pointer, message }`, `Unauthenticated`,
`Forbidden { permission }`, `OutOfScope`, `Conflict`, `RateLimited`,
`ProposalRequired`, `Internal`. `Internal` never carries detail to the caller;
every other variant is safe to show.

`OutOfScope` and `ProposalRequired` are reserved for B419c (credential scopes)
and B419b (write proposals); this part's hooks never produce them, but the
variants exist now so no later part has to change the enum a surface already
matched on.

## 3. Write policy (planned, B419b)

A `Read` tool runs. A `Write` tool runs directly only for a person in an
interactive browser session, or an API token holding the `apply` grant, on the
JSON API. MCP, the Assistant and any in-site AI always get a stored proposal a
person applies at `/admin/proposals`, re-checked through the invoker as that
person.

## 4. Credential grants (planned, B419c)

The user's permissions intersected with the credential's scope set
(`content:read`, `content:write`, `full`, mapped from permission names in one
table), an optional tool allowlist, an `apply` grant and an expiry; resolved
fresh on every call.

## 5. One audit record per invocation

`crates/kernel/src/tools/audit.rs` defines the kernel table `tool_invocation`
(migration `20261201300001_create_tool_invocation.sql`), not gated on the
`trovato_audit_log` plugin: time, tool, effect, channel, user, credential id
and kind, OAuth client id, input with every `x-sensitive` value replaced by
`"[redacted]"`, outcome (`ok`, `proposal`, or the `ToolError` kind), proposal
id, duration.

Writes, proposals, applies and denials are recorded on every surface; reads
are recorded for every caller that is not an interactive browser session
(`Channel::HttpSession`) — an MCP read, or a read made with an API token, is
still audited, because the caller there is a machine rather than a person
looking at their own screen.

Retention is site configuration (`site_config` key `tool_invocation`, default
90 days), pruned by the `cleanup_tool_invocations` cron task.
`/admin/reports/tools` (`administer site`) lists and filters it, the same
pattern as `/admin/reports/log`.

The existing `AuditTrail` content history (`services/audit.rs`) is unrelated
and unchanged: it is the content-history (`audit_log`) row the
`trovato_audit_log` plugin owns, for a human edit. `tool_invocation` is a
kernel table that exists whether or not that plugin is enabled, for a tool
call from any surface.

## 6. Surfaces are projections

Implemented in this part:

- **JSON API** (`crates/kernel/src/routes/tools_api.rs`): `GET /api/v1/tools`
  (every tool this caller may call, with schemas and effect),
  `GET /api/v1/tools/{name}`, `POST /api/v1/tools/{name}` (body is the input).
- **MCP** (`crates/mcp-server/src/server.rs`): `tools/list` and `tools/call`
  built from the registry through the invoker, with `annotations`
  (`readOnlyHint`, `destructiveHint`, `idempotentHint`), `outputSchema` and
  `structuredContent`.

Planned, not in this part:

- B419d: every other kernel JSON route becomes a thin adapter over a
  registered tool.
- B419e: plugins declare tools.
- B419f, B419g: MCP moves into the kernel, over HTTP.
- B419h: HTML forms call the invoker.
