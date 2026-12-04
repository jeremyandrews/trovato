# Tools: one definition, one invoker, one audit

Status: points 1, 2, 5 and the first half of 6 are built (B419a). Points 3, 4
and the later surfaces are **planned** and marked so below.

## Words

- A **tool** is one named operation.
- The **registry** holds every tool.
- The **invoker** is the only code that runs a tool.
- A **surface** is a way in: the JSON API, MCP, the AI Assistant, the in site
  AI, and the HTML forms.
- A **principal** is who is calling, through which **credential**: a browser
  session, an API token, or an OAuth token.

## 1. A tool is declared once

A tool lives in `crates/kernel/src/tools/` and carries:

- `name`: `[a-z][a-z0-9_]*`, at most 64 characters, prefixed by its owner
  (`item_create`, `category_list_tags`; plugin tools later are
  `<plugin>_<action>`). Underscores, not dots, because Anthropic's tool name
  rule is `^[a-zA-Z0-9_-]{1,64}$`.
- `title`, and a `description` written for a model to read.
- `input_schema` and `output_schema`: both JSON Schema 2020-12 objects, both
  required, generated from Rust types with `schemars`. Input objects default to
  `additionalProperties: false`. A property the audit must not store carries
  `"x-sensitive": true`.
- `effect`: `read`, `write` or `destructive` (a delete, or anything a person
  cannot undo from the UI). `idempotent`: bool.
- `permission`: the site permission the caller must hold to see or call the
  tool. Object level checks (may this user edit this item) stay in the services
  the handler calls; a handler never queries the database itself.
- A handler: `execute(ctx, input) -> output`, and for every `write` or
  `destructive` tool `describe(ctx, input) -> Description { summary, details }`,
  which changes nothing and says what `execute` would do. The registry refuses
  at boot a write or destructive tool without `describe`.

There is no per surface opt out. A registered tool exists on every surface,
filtered only by the caller's rights.

The registry also refuses a bad name and a duplicate name at boot.

## 2. The invoker

`tools::invoke(state, principal, channel, name, input, mode)` is the only code
that runs a handler. The handler entry points are private to the
`tools::invoke` module, and a test scans the source tree to keep it so.

The order, as built:

1. find the tool (`NotFound`);
2. validate the input against the whole input schema, with the `jsonschema`
   crate (`InvalidInput { pointer, message }`, the pointer is a JSON Pointer to
   the offending value);
3. resolve the principal: load the user and their permissions fresh
   (`Unauthenticated` for a missing, blocked or unknown user);
4. check the permission (`Forbidden { permission }`);
5. check the credential grant (a hook that grants everything until B419c);
6. apply the rate limit for the principal and effect (`RateLimited`);
7. apply the AI token budget when the channel is an AI one;
8. apply the write policy (a hook that executes until B419b);
9. run the handler;
10. in debug builds and tests, validate the output against `output_schema`;
11. write the audit row;
12. emit one tracing span (`tool.invoke`).

Validation runs before the permission check so a refusal never depends on a
caller guessing at inputs; a caller without the permission is told `Forbidden`
only after the input is well formed, and a tool the caller may not see is not
listed at all.

Errors are one typed enum: `NotFound`, `InvalidInput { pointer, message }`,
`Unauthenticated`, `Forbidden { permission }`, `OutOfScope`, `Conflict`,
`RateLimited`, `ProposalRequired`, `Internal`. Each is mapped once per surface
(`ToolError::status`, `ToolError::to_app_error`, and the MCP mapping in
`trovato-mcp`). `Internal` never carries detail to the caller; the detail goes
to the log.

## 3. Write policy (planned, B419b)

A `read` runs. A write runs directly only for a person in an interactive
browser session or an API token holding the `apply` grant on the JSON API; MCP,
the Assistant and any in site AI always get a stored proposal a person applies
at `/admin/proposals`, re-checked through the invoker as that person. Until
then the policy hook executes everything.

## 4. Credential grants (planned, B419c)

The user's permissions intersected with the credential's scope set
(`content:read`, `content:write`, `full`, mapped from permission names in one
table), an optional tool allowlist, an `apply` grant and an expiry; resolved
fresh on every call. Until then the grant hook grants everything.

## 5. One audit record per invocation

A kernel table `tool_invocation` (not gated on the audit log plugin) holds:
time, tool, effect, channel, user, credential id and kind, OAuth client id,
input with `x-sensitive` values replaced by `"[redacted]"`, outcome (`ok`,
`preview` for a describe call that changed nothing, `proposal`, or the error
kind), proposal id, and duration.

Writes, proposals, applies and denials are recorded on every surface. Reads are
recorded for every caller that is not an interactive browser session. A call to a
tool that does not exist is a denial too: it is recorded with effect `unknown`
and no input.
Retention is site config (`tools.audit_retention_days`, default 90 days),
pruned by cron. `/admin/reports/tools` lists and filters it. The existing
`AuditTrail` content history stays as it is.

## 6. Surfaces are projections

Built in B419a:

- JSON API: `GET /api/v1/tools` (what this caller may call, with schemas and
  effect), `GET /api/v1/tools/{name}`, `POST /api/v1/tools/{name}` (the body is
  the input).
- MCP: `tools/list` and `tools/call` from the registry, with `annotations`
  (`readOnlyHint`, `destructiveHint`, `idempotentHint`), `outputSchema` and
  `structuredContent`.

Planned: every kernel JSON route becomes a thin adapter over the invoker
(B419d), plugins declare tools (B419e), MCP moves into the kernel over HTTP
(B419f, B419g), and HTML forms call the invoker (B419h).

## The registered tools

| Tool | Effect | Permission |
| --- | --- | --- |
| `item_list` | read | `access content` |
| `item_get` | read | `access content` |
| `item_create` | write | `create content` |
| `item_update` | write | `access content` (object level check in the service) |
| `item_delete` | destructive | `access content` (object level check in the service) |
| `search_query` | read | `access content` |
| `content_type_list` | read | `access content` |
| `category_list` | read | `access content` |
| `category_list_tags` | read | `access content` |
| `gather_run` | read | `access content` (and the query's own permission) |
| `stage_list` | read | `use stages` |
| `stage_review` | read | `publish stages` |
| `stage_publish` | write | `publish stages` (a stale review is a conflict carrying the fresh review) |
| `stage_discard` | destructive | `publish stages` |
