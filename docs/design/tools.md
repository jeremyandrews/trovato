# Tools: one definition, one invoker, one audit

Status: points 1, 2, 5 and the first half of 6 are built (B419a), and point 3,
the write policy and proposals, is built (B419b). Point 4 and the later
surfaces are **planned** and marked so below.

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
5. check the credential grant (a token's tool allowlist; the scopes were applied to the
   permissions already, in step 3, by `auth_scope::effective_rights`);
6. apply the rate limit for the principal and effect (`RateLimited`);
7. apply the AI token budget when the channel is an AI one;
8. apply the write policy (section 3): a write that is not for this caller to
   run becomes a stored proposal and the steps after this one are skipped;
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

## 3. Write policy and proposals (built, B419b)

One rule for every surface, in `tools::proposals::runs_directly`:

- A `read` runs.
- A `write` or `destructive` call runs directly only for **(a)** a person in an
  interactive browser session (cookie plus CSRF, which the surface checked), or
  **(b)** an API token holding the `apply` grant, on the JSON API. The grant
  is read from the token row on every call.
- Every other caller gets a **proposal**, always: MCP, the Assistant and any in
  site AI channel, whatever their credential says.

A proposal: the invoker calls `describe` (as the requester, so a call that
cannot see its target fails here), stores one `tool_proposal` row and returns
`{ proposal_id, summary, effect, review_url }`, HTTP 202 on the JSON API and
`structuredContent` on MCP, where `tools/list` advertises this receipt as the
`outputSchema` of every write and destructive tool, since no write runs there.
The row holds the tool, the input as given, the
requester, the credential id and kind, the channel, the summary and details
`describe` produced, the effect, the state (`proposed`, `applied`, `rejected`,
`expired`), who decided and when, and when it expires (site config
`tools.proposal_expiry_days`, default 7, swept by cron).

**Applying** (`tools::proposals::apply`) runs the whole invoker again as the
person applying, in `execute` mode, on the stored input: the permission, the
rate limit and the service's object level checks all run now, so an item that
became inaccessible, or a person who lacks the permission, refuses the apply
and leaves the proposal open with the reason as its outcome. An apply claims the
row first, so two clicks cannot run one write twice, and a claim is never taken
over: an apply whose process died may already have made its change, so that
proposal is never run again and closes when it expires. The outcome a requester
reads is the ids the write produced or touched, never the output, which was read
with the applier's access. A high risk Assistant proposal needs the same
confirmation on its card, and applying an Assistant proposal checks the scope's
permissions again. Applying is possible only
from the review page (a session and a form token), never from a token or MCP.

**Reviewing** is `/admin/proposals` (the list: state, tool, channel and
requester filters) and `/admin/proposals/{id}` (summary, details, input with
sensitive values replaced, risk, Apply and Reject). A person sees their own
proposals, and everyone's with the permission `apply proposals`. `destructive`
is high risk and its Apply needs a confirmation box. Every proposal and every
decision is a `tool_invocation` row with the proposal id: `proposal` when it is
stored, `ok` or the refusal's kind when applied, `rejected` when rejected.

**`proposal_get`** (a read, input `proposal_id`) returns the state and outcome,
so an agent can see whether a person applied its proposal. A caller sees only
its own: another's is `NotFound`.

**The Assistant** uses the same table and the same apply path. Its tools are
still a plugin's (`tap_assistant_tool`), not registry tools, so its rows carry
the conversation and scope, only the conversation's owner sees them, and apply
hands them to the plugin dispatch as the person applying instead of the invoker.
B419e replaces that with registry tools.

## 4. Credential grants (built, B419c)

What a token may do is the user's permissions intersected with its grant,
computed by one function, `auth_scope::effective_rights(user, grant)`. The
invoker uses it to list and call tools, and `routes::helpers` uses the same
function for `get_user_context`, `user_context_for`, `require_login`,
`require_admin`, `require_permission` and their `_json` forms, so a token has
the same rights on the JSON API, on an admin page and over MCP.

The grant on an API token (`api_tokens`):

- `scopes`, at least one. One table in `auth_scope.rs` maps a permission name to
  the narrowest scope that grants it. `content:read`: `access content`,
  `access files`, `access user profiles`, `search content` and the read only
  `view` permissions (never `access administration pages` or `access metrics`).
  `content:write`: all of that, plus create, edit and delete content and
  comments, `publish content` and the built in text formats' `use` permissions.
  `full`: everything the user can do. A permission not in the table, every
  plugin permission and every `use ai` permission included, needs `full`.
- `tools`, an optional allowlist of exact tool names or `<owner>_*`. A tool
  outside it is not listed and is refused (`OutOfScope`).
- `apply`, default false: a write runs directly on the JSON API instead of
  becoming a proposal. Never honoured on MCP or an AI channel.
- `expires_at`, required, at most one year; `last_used` records use.

A token without `full` never carries the administrator flag: an
administrator's `content:write` token writes content and is refused every admin
page. The grant is not cached anywhere. The token middleware and the invoker
load the token (revoked, expired, owner blocked) and the user's roles on every
request; the MCP server holds only the raw token, and its session permission
cache is gone.

A token without `full` is refused account management: `/api/tokens`, everything
under `/user` (password, email, profile, sessions, passkeys, recovery codes,
account deletion, the token form). No token at all may use
`/oauth/authorize`, because only a person in a browser consents. No
`trovato_oidc_login` plugin exists yet, so there are no linked external accounts
to protect.

Seam for B419g: an OAuth principal's grant comes from `credential_grant_of` in
`tools/invoke.rs`, which holds no scopes (so grants nothing) until OAuth scopes
map onto a `TokenGrant`.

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
| `search_query` | read | `search content` (and `access content`) |
| `content_type_list` | read | `access content` |
| `category_list` | read | `access content` |
| `category_list_tags` | read | `access content` |
| `gather_run` | read | `access content` (and the query's own permission) |
| `stage_list` | read | `use stages` |
| `stage_review` | read | `publish stages` |
| `stage_publish` | write | `publish stages` (a stale review is a conflict carrying the fresh review) |
| `stage_discard` | destructive | `publish stages` |
| `proposal_get` | read | `access content` (a caller sees only its own proposals) |

## JSON routes as adapters (B419d, in progress)

A kernel JSON route is declared with `ApiRoutes::tool(method, path, binding,
doc)` instead of a handler. `ToolBinding` names the tool and says which path
parameters and query parameters become which input fields, and which body field
(if any) asks for a description instead of the call. The one adapter
(`routes/api_tools.rs`) builds the input, calls `tools::invoke` with channel
`api` and maps the answer: the output, a proposal (`202`), a conflict with its
detail (`409`) or the typed error. It holds no access check, validation or
write.

The router guard (`tests/tools_surface_guard_test.rs`) lists the declared
routes under `/api/` and fails on any that is neither an adapter nor on the
allowlist in `tools/surface_allowlist.rs`; a route not yet ported is on the
test's `pending` list, which it prints. Ported so far: the four stage routes.
`/api/v1/openapi.json` takes an adapter's request and response schemas from the
registry. The deprecated unversioned `/api/...` aliases are removed.

Parity: `GET /api/v1/tools` and MCP `tools/list` are both projections of
`tools::catalog`, and a test on each side compares it with the catalog for the
same caller.
