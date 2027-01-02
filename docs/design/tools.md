# Tools: one definition, one invoker, one audit

Status: points 1, 2, 5 and the first half of 6 are built (B419a), and point 3,
the write policy and proposals, is built (B419b). Plugins declare tools (B419e,
section 7). Point 4 is implemented for items (B419h); the later domains are **planned** and marked so below.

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
`crates/kernel/src/mcp`). `Internal` never carries detail to the caller; the detail goes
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
proposals, and everyone's with the permission `apply proposals` (one about a
profile only with `administer users` too; it is deleted with the profile). `destructive`
is high risk and its Apply needs a confirmation box. Every proposal and every
decision is a `tool_invocation` row with the proposal id: `proposal` when it is
stored, `ok` or the refusal's kind when applied, `rejected` when rejected.

**`proposal_get`** (a read, input `proposal_id`) returns the state and outcome,
so an agent can see whether a person applied its proposal. A caller sees only
its own: another's is `NotFound`.

**The Assistant** uses the same table and the same apply path. Its tools are
registry tools, the kernel's or a plugin's (B419e), called through
`tools::invoke_for_conversation`; its rows carry the conversation and scope, and
only the conversation's owner sees them. Applying one runs the invoker as the
person applying, after checking that the scope is still one they may open. Risk
on the card comes from the tool's effect: `destructive` is high, any other
write normal.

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
request; the `/mcp` route resolves the token from each request and hands the
handler the resolved holder, so a session holds no credential.

A token without `full` is refused account management: `/api/tokens`, everything
under `/user` (password, email, profile, sessions, passkeys, recovery codes,
account deletion, the token form). No token at all may use
`/oauth/authorize`, because only a person in a browser consents.

### OAuth tokens (B419g)

An OAuth access token is the same principal by another credential. One resolver
(`services::api_token::resolve`) answers for both kinds with a `TokenHolder`:
the user, the `TokenGrant` and the credential. The scope a person consented to
becomes the grant, with no tool allowlist and never `apply`, so
`auth_scope::effective_rights` decides for it exactly as for an API token, and
`credential_grant_of` in `tools/invoke.rs` reads the grant again from the sign
in's row on every call.

It is narrower than an API token in one way. It is given to somebody else's
program through a browser, so `middleware::api_token` holds it to `/mcp`, to
`GET` under `/api/` and to `POST /api/v1/tools/{name}`: every write it can make
passes the invoker, and becomes a proposal.

Consent itself is not a tool. `POST /oauth/authorize` is on the reviewed
allowlist with that reason: a tool is what a token can call, and no token may
let another program in. Taking a consent back is one (`oauth_consent_revoke`).
[mcp.md](../mcp.md) has the protocol and the security model.

## 5. One audit record per invocation

A kernel table `tool_invocation` (not gated on the audit log plugin) holds:
time, tool, effect, channel, user, credential id and kind, OAuth client id,
input with `x-sensitive` values replaced by `"[redacted]"`, outcome (`ok`,
`preview` for a describe call that changed nothing, `proposal`, or the error
kind), proposal id, and duration.

A person's profile is for them and holders of `administer users`, and a row has other
readers. So `item_update` and `item_translation_save` keep the values they were
given only where `id` names an item of the site that is no profile: otherwise, also where the
caller named the account in its place, the row has the ids and the language alone.
`item_create` of a profile, which is refused and never a proposal, keeps no value
either.

Writes, proposals, applies and denials are recorded on every surface. Reads are
recorded for every caller that is not an interactive browser session. A call to a
tool that does not exist is a denial too: it is recorded with effect `unknown`
and no input.
Retention is site config (`tools.audit_retention_days`, default 90 days),
pruned by cron. Each row names its site. `/admin/reports/tools` lists and filters
it, on a hosted site's own host that site's rows alone (`view site audit trail`). The existing
`AuditTrail` content history stays as it is.

## 6. Surfaces are projections

Built in B419a:

- JSON API: `GET /api/v1/tools` (what this caller may call, with schemas and
  effect), `GET /api/v1/tools/{name}`, `POST /api/v1/tools/{name}` (the body is
  the input).
- MCP: `tools/list` and `tools/call` from the registry, with `annotations`
  (`readOnlyHint`, `destructiveHint`, `idempotentHint`), `outputSchema` and
  `structuredContent`.

## 6a. Forms are a surface (B419h)

An HTML form handler parses the form, calls `tools::invoke` through
`routes::web_tool::run` as the signed in person in `execute` mode, and renders
the result or the typed error. The audit row names the channel `form` (the
tool contract has no `web` channel; `form` is the word the invoker already
has). Pages that only render may call services directly. The items and
revisions domain is the first moved: create, edit, delete, publish and
unpublish, revert, revision delete, clone and the bulk actions of the content
list. `docs/design/tools-coverage.md` lists every state changing route outside
`/api/` against its tool or `pending`; `tools_coverage_test` fails when a
handler changes state without the invoker and is neither allowlisted with a
reason nor on the pending list (`tests/tools_coverage_pending.txt`, the
handlers from before the rule, which only loses lines), when a listed handler
is no longer pending, or when the table is stale. A new admin write in a domain
that has not moved takes a tool of its own (B624a): `field_access_set`, the
Field access save, is the first, and "Adding an admin write" in
`tools-coverage.md` is the recipe.

Planned: every kernel JSON route becomes a thin adapter over the invoker
(B419d), and HTML forms call the invoker (B419h). MCP takes OAuth (B419g) and
is served by the kernel over HTTP at `/mcp` (B419f).

## The registered tools

| Tool | Effect | Permission |
| --- | --- | --- |
| `item_list` | read | `access content` |
| `item_get` | read | `access content` |
| `item_create` | write | `access content`, then `create {type} content` in the handler |
| `item_update` | write | `access content` (object level check in the service) |
| `item_delete` | destructive | `access content` (object level check in the service) |
| `item_publish` | write | `publish content` (and the object level check in the service) |
| `item_unpublish` | write | `publish content` (as `item_publish`) |
| `item_revert` | write | `access content` (the object level check in the handler) |
| `item_revision_delete` | destructive | `access content` (the object level check in the handler) |
| `item_translation_save` | write | `access content` (then who may translate the item, and the workflow of a moderated type, in the service) |
| `item_translation_remove` | write | `access content` (then as `item_translation_save`) |
| `item_translation_revert` | write | `access content` (then who may translate the item, in the service) |
| `item_translation_delete` | destructive | `access content` (then who may delete the item, in the service) |
| `item_clone` | write | `access content` (the service requires `may_clone` and view access to the source) |
| `item_bulk` | destructive | `access content` (each action's own permissions, asked before it runs and again per item) |
| `media_delete` | destructive | `access content` (the media rule's delete; refused while a published item or an open stage revision uses the media item, unless forced by `administer media`) |
| `search_query` | read | `search content` (and `access content`) |
| `search_weights_restore` | destructive | `administer site`; on a site's own host `administer site item types`, over the types whose search weights that site set |
| `content_type_list` | read | `access content` |
| `gather_restore` | destructive | `administer site`; on a site's own host `administer site gathers`, over the gathers that site changed |
| `content_type_restore` | destructive | `administer site`; on a site's own host `administer site item types`, over the types that site changed |
| `field_access_set` | write | `administer site`; on a site's own host `administer site item types`, over the types that site has and its own roles, never `owner` or `system` (a non administrator may give only the access they hold; a role may not change a field it may not see) |
| `image_style_create` | write | `administer image styles` (the `trovato_image_styles` plugin on) |
| `image_style_update` | write | `administer image styles` |
| `image_style_delete` | destructive | `administer image styles` |
| `image_set_create` | write | `administer image styles` |
| `image_set_update` | write | `administer image styles` |
| `image_set_delete` | destructive | `administer image styles` |
| `category_list` | read | `access content` |
| `category_list_tags` | read | `access content` |
| `gather_run` | read | `access content` (and the query's own permission) |
| `stage_list` | read | `use stages` |
| `stage_review` | read | `publish stages` |
| `stage_publish` | write | `publish stages` (a stale review is a conflict carrying the fresh review) |
| `stage_discard` | destructive | `publish stages` |
| `undo_stage_publish_review` | read | `publish stages` (changes nothing; before the undo is prepared it answers `prepared: false` with what goes back) |
| `undo_stage_publish` | write | `publish stages` (`review: true` prepares the undo and answers its review only; a stale review is a conflict carrying the fresh review) |
| `oauth_client_revoke` | destructive | `administer oauth clients` |
| `oauth_registration_set` | write | `administer oauth clients` |
| `oauth_consent_revoke` | destructive | `access content` (the caller's own consents only) |
| `role_list` | read | `administer users`; on a site's own host `administer site members`, that site's own roles only |
| `role_create` | write | as `role_list` (the every permission setting: an administrator of the network, never on a site; whether it requires a second factor: an administrator at the role's form in a browser alone) |
| `role_update` | write | as `role_list` (on a site, a role whose permissions the caller all holds, never `system`; whether it requires a second factor: an administrator at the role's form in a browser alone) |
| `role_permissions_set` | write | as `role_list` (only permissions the caller holds; on a site, never `system`, nothing network only, and never `owner`, which holds everything) |
| `role_delete` | destructive | as `role_list` (a role whose permissions the caller all holds, and none the site keeps) |
| `user_unlock` | write | `administer users`; on a site's own host `administer site members`, over that site's accounts (an account whose permissions the caller all holds) |
| `user_password_reset_send` | write | `administer site members`, on a site's own host only (the same accounts) |
| `user_second_factor_reset` | destructive | as `user_unlock`, but never the caller's own account, and only from the account's page in a browser: a token, an MCP client and the assistant are refused, and it is never a proposal |
| `site_settings_get` | read | `administer site settings`, on a site's own host only |
| `site_settings_save` | write | `administer site settings`, on a site's own host only (that site's name, slogan, email address for replies, front page and `llms.txt` text; no input names a site) |
| `tile_list` | read | `administer site`; on a site's own host `administer site tiles`, that site's own tiles only |
| `tile_get` | read | as `tile_list` (a tile of another site is no such tile) |
| `tile_create` | write | as `tile_list` (on a site, only a text format the caller may use, and a gather, menu and content types the site has) |
| `tile_update` | write | as `tile_create` (a field left out stays as it is; the body, format and type of a tile whose format the caller may not use are kept) |
| `tile_delete` | destructive | as `tile_list` |
| `menu_list` | read | `administer menus`; on a site's own host `administer site menus`, that site's own menus only |
| `menu_get` | read | as `menu_list` (a menu of another site is no such menu) |
| `menu_create` | write | as `menu_list` |
| `menu_update` | write | as `menu_list` (the label, the description and `max_depth`, how many levels its links may nest; the name never changes) |
| `menu_delete` | destructive | as `menu_list` (refused while the menu has a link or a tile shows it, and for the menus every site has) |
| `menu_link_create` | write | as `menu_list` (`path`: a path of the site, or a whole `http`, `https`, `mailto` or `tel` address; or `page`: the id of a page the caller may view, followed at whatever address it has; `fields`: values of the fields the site added to its links) |
| `menu_link_update` | write | as `menu_link_create` (a field left out stays as it is; a path the link has already changes nothing without `as_written`; with `revision`, only while the link is at that revision; never a link a plugin owns) |
| `menu_link_delete` | destructive | as `menu_list` (never a link a plugin owns) |
| `menu_override_set` | write | as `menu_list` (the title, weight, parent and visibility of an entry a plugin put in the menu; a field left out is as the plugin says, and with none of them nothing is said of it any more) |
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

## 7. Plugin tools (B419e)

A plugin exposes an operation to machines in exactly one way: it declares a tool
and answers it through one tap. Nothing else about a plugin operation differs
from a kernel tool: the JSON API, MCP and the Assistant reach it through the
same invoker, access checks, write policy and audit.

**Declaration.** `tap_tools` is dispatched once at boot, without services, and
returns `ToolDeclaration`s: `name`, `title`, `description`, `input_schema`,
`output_schema`, `effect`, `idempotent`, `permission` and `describe`. The
gathering is `tools::PluginTools::from_tap_results_checked`. A declaration is
dropped, with the reason recorded (`PluginTools::rejections`) and shown on
`/admin/plugins`, never a failed boot, when:

- the name is not `<plugin>_<action>` (`[a-z][a-z0-9_]*`, at most 64
  characters, starting with the plugin's own name and an underscore);
- it clashes with a kernel tool (the kernel registry is consulted first, so a
  plugin cannot shadow one) or with another plugin's tool;
- a schema is not a JSON Schema object that compiles (the input schema must be
  `"type": "object"`);
- the permission is not a kernel permission or one the plugin declares in
  `tap_perm`;
- `effect` is `write` or `destructive` and `describe` is false.

**Execution.** `tap_tool` is called only by the invoker (the handlers built from
a declaration live in `tools/plugin.rs` and are reachable only through `Tool`'s
private entry points), with `{tool, input, mode, user_id, channel,
proposal_id}`, and answers `{ok, output, summary, error}`. It runs with
services and the caller's real permissions (credential scopes applied). The
input was validated and the permission checked before the tap ran; in debug
builds and tests the output is validated against `output_schema`. A failure
kind `not_found`, `invalid_input`, `forbidden` or `conflict` maps to the same
`ToolError`; any other is `Internal`, its message logged.

A `write` or `destructive` tool answers `describe` with a `summary` and changes
nothing; the SDK's `assert_tools_describe_without_changing_anything` lets a
plugin prove it, comparing a snapshot of what the tool changes before and after.

**Live enable and disable.** The set is per `AppState`. Every plugin that
declared tools stays in it; the tools of a plugin that is enabled are live, and
only live tools are listed (`catalog`) or found (`invoke`, `describe_tool`,
`descriptor_of`). `AppState::set_plugin_enabled` and the plugins admin toggle
flip a plugin's tools with `PluginTools::set_plugin_live`, which bumps
`PluginTools::change_count`. The MCP surface compares that count between
requests to send `notifications/tools/list_changed` (B419f wires the
notification). A server only has the WASM of the plugins it loaded at startup,
so enabling a plugin that was disabled at startup adds its tools at the next
restart; disabling one removes them at once.

**What `tap_api` was.** `tap_api` is gone. A JSON operation a plugin served
through it is a tool. A page for a browser (HTML, a form, a redirect, a
download) is a plugin page route: a menu entry with `handler_type = "route"` and
a `callback`, served by `tap_page`. The menu registry drops a plugin entry with
`handler_type = "api"` (recorded and shown like a dropped tool), so the router
guard covers plugin routes with no plugin allowlist: no plugin route can be a
JSON route that is not a tool.

**Assistant scopes.** `AssistantScope.tools` is a list of registered tool names.
A scope naming an unknown tool is dropped at boot with a reason; a tool that
leaves the registry later (its plugin is disabled) is no longer offered to the
model and any call to it is refused. A scope keeps its prompt, its
`tap_assistant_context` and its launcher.
