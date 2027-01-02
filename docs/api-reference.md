# Trovato CMS — API Reference

Trovato exposes a JSON API suitable for headless CMS usage. All endpoints
accept and return `application/json` unless otherwise noted.

## Conventions

- **One prefix.** Every kernel JSON endpoint is under `/api/v1` and answers
  with the `x-api-version: 1` header. The unversioned paths served before
  (`/api/items`, `/api/search`, `/api/tokens`, ...) are gone; see
  `UPGRADING.md`. Plugin routes keep the paths their plugins declare.
- **One list shape.** Every list is a page:

  ```json
  {"data": [...], "total": 42, "page": 1, "per_page": 20}
  ```

  and takes `page` (from 1) and `per_page`; `limit` and `offset` are accepted
  as their aliases. `per_page` is clamped to each list's maximum. `total` is
  the size of the matching set; on a list an access check thins after the
  query, a page may hold fewer entries than `per_page`.
- **One error shape.** Every error is an `AppError` body (`message`, and
  `errors` for a validation failure).
- **One document.** `GET /api/v1/openapi.json` is the OpenAPI 3.0 document,
  generated from the router: every kernel route, every alias (deprecated) and
  every enabled plugin's `api` routes.

---

## Authentication

### Session Cookies

Login with username/password to receive a session cookie:

```
POST /user/login/json
Content-Type: application/json

{"username": "admin", "password": "secret"}
```

**Response (200):**
```json
{"success": true, "message": "Login successful"}
```

An account with two-factor authentication also sends `code`, the code its
authenticator app shows or an unused recovery code:

```json
{"username": "admin", "password": "secret", "code": "123456"}
```

`code` is a string, since a code can start with a zero.

Without one the answer is `401` with `"code": "second_factor_required"`, with a
wrong or used one `401` with `"code": "second_factor_invalid"`. Neither signs
anybody in. A wrong code counts toward the account's sign in lock.

When one of the account's roles requires a second factor and the account has none, the
answer is `200` and the session opens nothing yet:

```json
{
  "success": true,
  "message": "Login successful",
  "required_action": "second_factor_setup_required",
  "location": "/user/two-factor"
}
```

When the password has expired too, that comes first: the answer has neither field, and every
other request answers `403` until it is changed. After that, every other request of the
session answers `403` with `"code": "second_factor_setup_required"` until a person has set one up at `location`. An
account whose only second factor is a passkey answers `403` with
`"code": "passkey_required"`: it signs in through `/user/webauthn/login/start`.

The `Set-Cookie` header contains the session ID. Include `credentials: "include"`
in fetch requests to send it cross-origin (requires specific CORS origins).

### CSRF Tokens

A request signed in by session cookie that changes something (any method but
`GET` and `HEAD`) carries a CSRF token in an `X-CSRF-Token` header. A page gives
its scripts one in `<meta name="csrf-token">`. Tokens are single use, so every
answer to a request whose header token was accepted, an error answer included,
carries the next one in its own `X-CSRF-Token` header; send that one next.
`Trovato.fetch` in `static/js/trovato.js` does both. A request authenticated by
a bearer token needs no CSRF token.

### Adding a passkey, an app or recovery codes

A session alone does not add a way into its account. `POST /user/webauthn/register/start`
and `POST /user/recovery-codes/generate` take, in their JSON body, the proof the account
gives: `current_password`, `code` (a string: a code from the app or an unused recovery
code), or `passkey`, the assertion of one of the account's passkeys. Which one is accepted
depends on the account: a code when it has an authenticator app; a passkey when a role
requires a second factor and it has a passkey that works on this site; the password, or a
passkey, when it has a password; a passkey when it has only a passkey; and otherwise a sign
in made in this session less than 10 minutes ago, with an empty body.

```
POST /user/webauthn/register/start
Content-Type: application/json
X-CSRF-Token: <token>

{"current_password": "secret"}
```

Every start needs its own proof. Without one, or with one of a kind the account may not
give, the answer is `403`:

```json
{
  "code": "proof_required",
  "message": "Current password is required.",
  "request_id": "…",
  "proofs": ["password"],
  "field": "current_password"
}
```

`proofs` lists what the account may give (`code`, `passkey`, `password`,
`recent_sign_in`). A wrong password, code or assertion answers `403` with
`"code": "proof_wrong"`, a locked account `"code": "proof_locked"`, a sign in that is too
old `"code": "sign_in_again"`, and the account's limit of 5 a minute `429`. A wrong
password or code counts toward the sign in lock, as at sign in.

For a passkey, first `POST /user/webauthn/proof/start` with
`{"purpose": "add_passkey"}` (or `"set_up_app"`, `"recovery_codes"`, `"link_provider"`).
The answer holds `options` for `navigator.credentials.get()`, offering only the passkeys
that work on this site, and the next `csrf_token`. Send what the browser returns as
`passkey`. It proves one request, of that purpose, for that account, within five minutes.

`POST /user/webauthn/register/finish` refuses with `403` `"code": "proof_no_longer_accepted"`
when the account changed after the start in a way the proof would not be accepted for now:
an app was turned on or replaced, a role began to require a second factor, the password
changed, or the passkey that gave the proof was removed.

Removing the password or a passkey ends the session's recent sign in: an account left
with neither signs in again before it adds one.

The pages `/user/two-factor` and `/user/linked-accounts` ask the same, in form fields of
the same names (the assertion as JSON in `passkey_proof`). They are pages, not JSON: a
refused proof draws the page again, `422`, with the reason at the field.

### Bearer Tokens

For external frontends, Bearer tokens avoid cookie/CORS complexity.

**Create a token** (requires session auth and a CSRF token; the page `/user/tokens`
makes one too):

```
POST /api/v1/tokens
Content-Type: application/json
Cookie: <session>
X-CSRF-Token: <token>

{"name": "My Frontend"}
```

**Response (201):**
```json
{"id": "<uuid>", "name": "My Frontend", "token": "<raw-token>"}
```

Save the `token` value — it is shown only once.

**Use the token** on any request:

```
GET /api/v1/items
Authorization: Bearer <raw-token>
```

### Logout

```
GET /user/logout
```

---

## Common Patterns

### Pagination

List endpoints accept:

| Parameter  | Default | Range   | Description           |
|------------|--------:|--------:|-----------------------|
| `page`     |       1 |   1+    | 1-indexed page number |
| `per_page` |      20 | 1–100   | Results per page      |

**Note:** The Search API uses `limit` instead of `per_page` (see Search section).

Response includes a `pagination` object (or top-level fields):

```json
{
  "total": 42,
  "page": 1,
  "per_page": 20,
  "total_pages": 3
}
```

### Including Related Data

Some endpoints support `?include=author` (comma-separated). When included,
the response embeds related objects instead of just IDs.

### Error Responses

Every error from a kernel route is one JSON shape:

```json
{
  "code": "not_found",
  "message": "Comment not found",
  "request_id": "01a1fe41-419c-7007-8397-218151015cdd"
}
```

`code` is machine-readable (`bad_request`, `unauthorized`, `forbidden`,
`not_found`, `conflict`, `validation_failed`, `rate_limited`,
`internal_error`, ...), `message` is safe to show a person, and `request_id`
appears in the server log beside the failure. A validation failure adds
`details`, one `{field, code, message}` per field. A `429` carries
`Retry-After`.

`401` means nobody is signed in (no session, or the account is blocked or
gone); `403` means a signed-in caller may not do this.

Errors from a plugin's own API routes add `error`, the same string as
`message`, for clients written before the shapes were unified; it goes away in
2.0. The block editor's image upload keeps the Editor.js protocol's
`{"success": 0}`, which the editor reads.

### Timestamps

All timestamps are **Unix epoch seconds** (i64).

### IDs

Most resource IDs are UUIDv7. Categories and queries use string identifiers.

---

## Items

The item reads require `access content` (401 anonymous, 403 signed in), as
the MCP tools do. A caller who is not the site administrator lists published
items only, whatever `status` they ask for; an unpublished item they may see is
reached by its id. A title longer than 1000 bytes is refused on every write
path, and so is a search or autocomplete `q` longer than 1000 bytes.

### List Items

```
GET /api/v1/items?page=1&per_page=20&include=author
```

| Query Param | Type   | Description                     |
|-------------|--------|---------------------------------|
| `type`      | string | Filter by content type          |
| `status`    | i16    | Filter by status                |
| `author_id` | UUID   | Filter by author                |
| `page`      | int    | Page number (default 1)         |
| `per_page`  | int    | Results per page (default 20)   |
| `include`   | string | Comma-separated: `author`       |

**Response (200):**
```json
{
  "data": [
    {
      "id": "<uuid>",
      "type": "blog",
      "title": "Hello World",
      "status": 1,
      "author_id": "<uuid>",
      "author": {"id": "<uuid>", "name": "admin"},
      "created": 1708000000,
      "changed": 1708000000,
      "promote": 0,
      "sticky": 0,
      "fields": {},
      "stage_id": "live"
    }
  ],
  "total": 1,
  "page": 1,
  "per_page": 20
}
```

### Get Item

```
GET /api/v1/item/{id}?include=author
```

Returns a single item object (same shape as list items). A media item is
returned to whoever may see it. A comment answers 301 to
`/api/v1/comment/{id}` when the caller may read it. A tag and a profile have no
JSON resource of their own: they answer 301 to the tag's page and to
`/user/{id}`, when that page exists and the caller may see the item. Everything
else, a form submission included, is a 404.

### List Content Types

```
GET /api/v1/content-types
```

Returns a page of content type machine names.

### List Items by Type

```
GET /api/v1/items/{type}
```

Returns a page of the items of the given content type (`id`, `title`,
`item_type`, `status`).

---

## Comments

### List Comments

```
GET /api/v1/item/{item_id}/comments?page=1&per_page=20&include=author
```

**Response (200):**
```json
{
  "data": [
    {
      "id": "<uuid>",
      "item_id": "<uuid>",
      "parent_id": null,
      "author_id": "<uuid>",
      "author": {"id": "<uuid>", "name": "admin"},
      "subject": "Great post!",
      "body": "Great post!",
      "body_html": "<p>Great post!</p>",
      "status": 1,
      "created": 1708000000,
      "changed": 1708000000,
      "depth": 0
    }
  ],
  "total": 1,
  "page": 1,
  "per_page": 20
}
```

When the comment's type adds fields ([comment items](design/Design-Content-Model.md#comment-items)),
the object also has `fields`, their values by field name, without those the
caller may not see: `"fields": {"rating": 4}`. It is absent when there is
nothing to show. This holds for every answer that carries a comment.

### Create Comment

Requires authentication. `subject` is optional plain text (never a text
format), trimmed, capped at 255 characters, and absent when empty.

```
POST /api/v1/item/{item_id}/comments
Content-Type: application/json

{"subject": "Re: the article", "body": "Nice article!", "parent_id": null}
```

`fields` holds the values of the fields the comment type of the item's content
type adds: `{"body": "Nice article!", "fields": {"rating": 4}}`. A name the type
does not add is a 400. A value that breaks a field's constraints is a 422 whose
`details` name the field and the code (`required`, `min`, `max` and so on), as
for an item, and a field the caller may not write is refused.

A value of another kind than its field's is a 422 with the code `shape`: a whole
number is a JSON number, `4`, not `"4"` or `3.7`. A field that takes several values
takes a list, also of one, `[4]`, and a field that takes one value no list. `null`
empties a field. A value the comment holds already
and an edit sends again is not judged.

**Response (200):** Comment object.

### Get Comment

```
GET /api/v1/comment/{id}?include=author
```

### Update Comment

Requires authentication. Must be comment author or admin. `subject` absent
leaves it unchanged; present (including `""`) replaces it, independently of
`body`, so a request can change one without the other. `fields` changes the fields
it names and leaves the others as they are; `null` empties one. A field you may see
but not change is refused, and so is the whole request: nothing of it is saved. So
send the fields you change, not all of those you read.

```
PUT /api/v1/comment/{id}
Content-Type: application/json

{"body": "Updated text"}
```

### Delete Comment

Requires authentication. Must be comment author or admin.

```
DELETE /api/v1/comment/{id}
```

**Response:** `{"deleted": true}`

---

## Search

```
GET /api/v1/search?q=hello&page=1&per_page=10
```

| Query Param | Default | Range | Description        |
|-------------|--------:|------:|--------------------|
| `q`         |         |       | Search query       |
| `type`      | all     |       | Only these content types; repeat it or give a comma list (`type=page,story`). A type the site lacks is ignored |
| `sort`      | `relevance` |   | `relevance`, `newest`, `oldest` or `title`; anything else is `relevance`. Ties break on the item id |
| `page`      |       1 |   1+  | Page number        |
| `per_page`  |      10 | 1–50  | Results per page (`limit` is an alias) |

The one JSON search. An empty `q`
answers an empty page.

Needs `search content` and `access content`; what it returns and counts is in
[admin-permissions.md](admin-permissions.md#search).

**Response (200):**
```json
{
  "data": [
    {
      "id": "<uuid>",
      "type": "blog",
      "title": "Hello World",
      "rank": 0.85,
      "snippet": "...the <b>hello</b> world post...",
      "url": "/item/<uuid>"
    }
  ],
  "total": 1,
  "page": 1,
  "per_page": 10
}
```

---

## Gather (Queries)

A gather may declare the permission a viewer needs to run it, in its definition:
`"access": { "permission": "..." }`. Every endpoint below checks it before the
query runs: `/api/v1/queries` leaves out a gather the caller may not run, and the
other two answer 403 with a JSON `error` body (`Permission required: ...`).
Administrators pass. A lightweight-record gather (`record_type`) that declares
none requires `access content`. [Gathers that require a
permission](plugin-development.md#gathers-that-require-a-permission) covers the
HTML pages, route aliases, feeds and menu links.

### List Queries

```
GET /api/v1/queries
```

Lists the gathers the caller may run.

**Response (200):**
```json
{
  "data": [
    {
      "query_id": "blog_listing",
      "label": "Blog",
      "description": "Recent blog posts",
      "plugin": "core"
    }
  ],
  "total": 1,
  "page": 1,
  "per_page": 100
}
```

### Get Query Definition

```
GET /api/v1/query/{query_id}
```

Returns full query configuration including definition, display settings, filters,
and sorts.

### Execute Query

```
GET /api/v1/query/{query_id}/execute?page=1&stage=live
```

Exposed filters can be passed as query parameters. The gather sets the page
size; `page` picks the page.

**Response (200):**
```json
{
  "data": [ ... ],
  "total": 42,
  "page": 1,
  "per_page": 10
}
```

On a site where a plugin votes on item access, an Item gather is access checked
one bounded scan of candidates at a time (`GATHER_ACCESS_MAX_SCAN`). Past that
scan the response says so beside the four fields above: `total_is_lower_bound: true` when `total` is only what the
scan counted, `access_capped: true` when the page is short because the scan
stopped, and `next`, the request to send for the rest, whenever `page + 1`
alone is not it:

```json
{
  "data": [ ... ],
  "total": 1010,
  "page": 101,
  "per_page": 10,
  "total_is_lower_bound": true,
  "next": { "page": 102, "page_at": "1010.4f1c...0d2e.0.9a8b7c6d5e4f" }
}
```

Send `page_at` back as given, with `page` (a query parameter here, a
field of the body for the ad hoc query below). The fields are left out when they
would say nothing, so a gather that fits one scan answers in the four field
shape. The guarantee is in
[Design-Query-Engine.md](design/Design-Query-Engine.md#paging-guarantee).

### Ad-Hoc Query

```
POST /api/v1/gather/query
Content-Type: application/json

{
  "definition": { "base_table": "item", "item_type": "blog", ... },
  "display": { "format": "list", "items_per_page": 10, ... },
  "page": 1,
  "stage": "live",
  "filters": {}
}
```

Returns the same response shape as Execute Query.

Requires `administer site`. Any other caller, including an anonymous one, gets a
403 with a JSON `error` body. The endpoint runs a definition the caller wrote, so
it takes the permission that guards the gather builder screens whose preview
calls it.

What a definition may read is checked on every gather, not only this one: named
gathers, plugin-seeded and config-imported gathers, and includes are held to the
same rules, and a definition that breaks them is refused before any SQL runs.

- `base_table` is `item`. A lightweight-record gather names its `record_type`
  instead, and reads that record's table. Its rows hold only the fields the
  record type declares, whatever the table holds besides, and its `fields` may
  name only those ([Lightweight record
  types](plugin-development.md#lightweight-record-types)).
- A relationship may join only `item`, `item_translation`, `category`,
  `category_tag`, `category_tag_hierarchy`, `url_alias` or `file_managed`.
- No definition may read account, credential, token, permission or secret
  tables (`users`, `roles`, `api_tokens`, `oauth_client`, `webhook` and the
  rest of the list in `gather_service.rs`), nor any `pg_` or `_sqlx` table,
  whatever it names them as.
- A field, filter or sort may not name a column called `pass`, `password`,
  `secret` or `token`, or one ending in `_hash`, `_secret` or `_token`.

### Filters that use the page

A filter's `value` is usually a fixed number, string, boolean, UUID or list,
compared against as written. It can instead name something read off the page
at query time (`ContextualValue`, `crates/kernel/src/gather/types.rs`):

| Reads                                  | JSON spelling                             |
|-----------------------------------------|--------------------------------------------|
| The signed-in viewer's id (or anonymous) | `"current_user"`                           |
| The current Unix timestamp              | `"current_time"`                           |
| Today's date, `YYYY-MM-DD`              | `"current_date"`                           |
| A URL query-string argument              | `{"url_arg": "cat"}`                       |
| The id of the item the page shows       | `"current_item"`                           |
| A field of the item the page shows       | `{"current_item_field": "tags"}` (also written `"current_item.fields.tags"`) |

`current_item`/`current_item_field` resolve against the item a page is
showing (an item view, most often), which a tile placed in its sidebar can
read without a copy per item:

- **Other articles.** `{"field": "id", "operator": "not_equals", "value": "current_item"}`
  lists every other article, never the one shown.
- **Related by tag.** `{"field": "fields.tags", "operator": "has_any_tag", "value": {"current_item_field": "tags"}}`
  lists items sharing one of the shown item's tags. Combine it with the
  `not_equals` filter above to drop the item itself from its own "related"
  list.

A gather naming `current_item`/`current_item_field` on a page with no item in
view (a gather's own listing, the front page) is never left unconstrained: it
renders nothing rather than every row. The admin gather builder's value
source select writes and reads every one of these spellings; a fixed value
typed exactly as one of the bare keywords above (`current_item`,
`current_user`, `current_time`, `current_date`) is refused, since that exact
spelling always reads back as the matching value source, never as literal
text.

---

## Categories & Tags

### Categories

| Method   | Path                  | Description        |
|----------|-----------------------|--------------------|
| `GET`    | `/api/v1/categories`     | List all           |
| `POST`   | `/api/v1/category`       | Create             |
| `GET`    | `/api/v1/category/{id}`  | Get one            |
| `PUT`    | `/api/v1/category/{id}`  | Update             |
| `DELETE` | `/api/v1/category/{id}`  | Delete (204)       |

Category object:
```json
{
  "id": "topics",
  "label": "Topics",
  "description": "Content topics",
  "hierarchy": 1,
  "weight": 0
}
```

### Tags

| Method   | Path                                | Description              |
|----------|-------------------------------------|--------------------------|
| `GET`    | `/api/v1/category/{cat_id}/tags`       | List tags in category    |
| `GET`    | `/api/v1/category/{cat_id}/roots`      | Root-level tags only     |
| `POST`   | `/api/v1/tag`                          | Create tag               |
| `GET`    | `/api/v1/tag/{id}`                     | Get tag                  |
| `PUT`    | `/api/v1/tag/{id}`                     | Update tag               |
| `DELETE` | `/api/v1/tag/{id}`                     | Delete tag (204)         |

Tag object:
```json
{
  "id": "<uuid>",
  "category_id": "topics",
  "label": "Rust",
  "description": null,
  "weight": 0,
  "created": 1708000000,
  "changed": 1708000000
}
```

### Tag Hierarchy

| Method | Path                        | Description                    |
|--------|-----------------------------|--------------------------------|
| `GET`  | `/api/v1/tag/{id}/parents`     | Parent tags                    |
| `PUT`  | `/api/v1/tag/{id}/parents`     | Set parents (`{parent_ids:[]}`) |
| `GET`  | `/api/v1/tag/{id}/children`    | Direct children                |
| `GET`  | `/api/v1/tag/{id}/ancestors`   | All ancestors with depth       |
| `GET`  | `/api/v1/tag/{id}/descendants` | All descendants with depth     |
| `GET`  | `/api/v1/tag/{id}/breadcrumb`  | Root-to-current path           |

Every `GET` above that answers more than one category or tag answers a page
(`data`, `total`, `page`, `per_page`; default 100, max 500), the breadcrumb and
the ancestors in their order.

---

## Stages

Review what publishing a stage will change, then publish exactly that
(`docs/design/stage-workflow.md`, section 10). `{id}` is a stage's UUID or
machine name. Listing needs `use stages`; the rest need `publish stages`, and
answer 403 without it. POSTs need `X-CSRF-Token` with a session cookie, or a
Bearer token.

### List Stages

```
GET /api/v1/stages
```

**Response (200):** `[{"id", "machine_name", "label", "is_live", "has_changes"}]`.
`has_changes` is true when the stage holds an item, config, a URL alias, a
menu link or a deletion.

### Review a Stage

```
GET /api/v1/stages/{id}/review?overwrite=item:<id>&overwrite=url_alias:/about&cancel_on_conflict=false
```

Writes nothing. Every conflict is planned as Skip unless named by an
`overwrite` parameter (repeatable, `type:id`); `cancel_on_conflict=true`
plans to publish nothing if there is any conflict.

**Response (200):** a `StageReview`: `items`, `aliases`, `menu_links` and
`deletions` (each entry with a `key` and an `outcome` of `publishes`,
`removed` or `held_back`; each deletion with `takes_with_aliases` and
`takes_with_menu_links`; a new item's `translations` and a deletion's
`takes_with_translations`, each with `id`, `language`, `title` and
`revision_id`, left out when there are none), `conflicts` (`code` of `cross_stage`,
`live_modified`, `missing_target` or `needed_by_skipped`, `entity_key`,
`label`, `other_stage`,
`live_changed_at`, `live_changed_by`, `choice`, `skip_keeps`,
`overwrite_loses`), `held_back` (`key`, `reason`, `detail`), `counts` and
`fingerprint`.

### Publish a Stage

```
POST /api/v1/stages/{id}/publish
Content-Type: application/json

{"fingerprint": "<hex from the review>", "overwrite": ["item:<id>"], "cancel_on_conflict": false}
```

Ask for the plan the review was asked for: the fingerprint covers the plan,
so an `overwrite` list or `cancel_on_conflict` that changes the plan does not
match the review, while an `overwrite` key that names no conflict changes
nothing.

**Response (200):** a `PublishOutcome`: `publish_id` (the publish record,
`null` when cancelled or failed), `fingerprint`, `result` (`success`,
`items_published`, `items_deleted`, `dependents_published`, `conflicts`,
`failed_phase`, `error_message`) and `items` (each item changed or deleted
with `live_revision_before` and `live_revision_after`). A failed phase is
rolled back; `error_message` names the phase, and the cause is in the server
log.

**Response (409):** the stage or Live changed since the review; nothing was
written. `{"error": "conflict", "message", "detail": <StageReview>}`, the
review holding the fingerprint to publish it as it is now.

### Discard from a Stage

```
POST /api/v1/stages/{id}/discard
Content-Type: application/json

{"entity": "item:<id>", "preview": false}
```

Removes one entry from the stage, never touching Live: `item:<id>` (with the
stage's aliases and menu links to it), `url_alias:<id or path>`,
`menu_link:<id>` or `deletion:<type>:<id>`. With `"preview": true` it only
answers what would go. **Response (200):** `{"stage_id", "entity_key",
"removed": {"items", "aliases", "menu_links", "deletions"}}`; 404 when the
stage holds no such entry; 400 for a staged menu link that a menu link not on
the stage hangs under, since removing it would change that link.

On a site's own host these work on that site's stages, with the permissions
its roles hold there. A stage of another site answers 404, as one that does not
exist.

---

## Batch Operations

A batch runs one of the content list's bulk actions: `publish`, `unpublish`,
`promote`, `demote`, `sticky`, `unsticky`, `delete` or `move_to_stage`. The
content list's bulk form and this endpoint share one executor. It works in
chunks of 100 items, as the user who submitted the batch: before every chunk it
reads the batch again (a cancelled batch stops) and reads the user's roles from
the database, and a user who no longer holds the permissions of the action stops
the run, which is marked `failed`. An item the user may not change counts as
failed and is left alone.

### Create Batch

```
POST /api/v1/batch
Content-Type: application/json
X-CSRF-Token: <token>

{"operation_type": "publish", "params": {"item_ids": ["<uuid>", "<uuid>"]}}
```

`move_to_stage` also takes `"stage": "<stage uuid>"` in `params`. Each id counts
once. A selection of 100 items or fewer has run when the call returns; a larger
one is queued and runs in the background.

**Response (201):**
```json
{"id": "<uuid>", "status": "complete"}
```
`status` is `pending` for a queued batch.

**Errors:** 400 when `operation_type` names no bulk action, or `params` do not
name at least one item id (or, for a move, a stage); 401 when nobody is signed
in; 403 when the CSRF token is missing or the caller does not hold the
permissions the action needs (the same ones the content list asks: `publish`
needs an edit permission and `publish content`, `delete` a delete permission).

### Get Status

```
GET /api/v1/batch/{id}
```

Only the user who created the batch, or an administrator, can read it.

**Response (200):**
```json
{
  "id": "<uuid>",
  "operation_type": "publish",
  "status": "running",
  "progress": {
    "total": 250,
    "processed": 100,
    "percentage": 40,
    "current_operation": "Publish selected"
  },
  "result": {"succeeded": 100, "failed": 0, "chunks": 1},
  "error": null,
  "created": 1708000000,
  "updated": 1708000100
}
```

Status values: `pending`, `running`, `complete`, `failed`, `cancelled`.

When the batch is `complete`, `result` is `{ "succeeded", "failed", "chunks",
"message" }`, where `message` is the sentence the content list shows ("250 items
published." or "5 items published. Failed: 3."). A `failed` batch has the reason
in `error`.

### Cancel Batch

```
POST /api/v1/batch/{id}/cancel
```

Returns 409 if the operation already finished.

### Delete Batch

```
DELETE /api/v1/batch/{id}
```

**Response:** 204 No Content.

### Export a Gather

```
POST /api/v1/gather/{query_id}/export
X-CSRF-Token: <token>
```

Runs a stored gather over content items in the background, as the signed in
user, into a private file. Every row is checked for item and field access as that
user; the order is the item id. See
[the batch executor for gathers](design/gather-batch-executor.md).

**Response (202):**
```json
{"export_id": "<uuid>", "batch_id": "<uuid>", "download_url": "/api/v1/gather-export/<uuid>/download"}
```

Progress is `GET /api/v1/batch/{batch_id}` (`progress.processed` is the rows
written; `progress.total` is `0` until the export completes).

**Errors:** 401 when nobody is signed in; 403 when the CSRF token is missing or
the user may not run the gather; 404 for a gather this site does not serve; 409
when the user already has an export queued or running on this site; 422 when the
gather cannot be exported (not over `item`, grouped, joined or network wide).

### Download a Gather Export

```
GET /api/v1/gather-export/{id}/download
```

Streams the file (JSON Lines, one row per line) with `Cache-Control: no-store,
private` and an attachment `Content-Disposition`, once, to the user who asked,
on the site they asked from. 404 for anyone else, an administrator included; 409
while the export runs; 410 once it was downloaded, expired (24 hours after it
finished), failed or cancelled.

---

## API Tokens

All token management endpoints require an authenticated session.

A person manages their own tokens at `/user/tokens`, linked from their account
page (`/user/profile`). The page lists each token's name, when it was created,
last used and expires; creates one (a name, and an optional expiry in days) and
shows the raw token once; and revokes one. It calls the endpoints below with the
page's CSRF token, so it does nothing an API client cannot.

A token request is counted against its user's rate limit, at the count of the
user's role (see "Rate Limits" in `INSTALL.md`).

### Create Token

```
POST /api/v1/tokens
Content-Type: application/json
X-CSRF-Token: <token>

{"name": "My Frontend", "expires_in_days": 90}
```

| Field             | Type   | Required | Description                               |
|-------------------|--------|----------|-------------------------------------------|
| `name`            | string | yes      | Display name (1–255 chars)                |
| `expires_in_days` | int    | no       | Days until expiry. Omit for no expiration |

**Response (201):**
```json
{
  "id": "<uuid>",
  "name": "My Frontend",
  "token": "abcdef0123456789...",
  "expires_at": 1715000000
}
```

The `token` field is the raw Bearer token — store it securely, it cannot be
retrieved again. A maximum of 25 tokens per user is enforced.

### List Tokens

```
GET /api/v1/tokens
```

**Response (200):**
```json
{
  "data": [
    {
      "id": "<uuid>",
      "name": "My Frontend",
      "created": 1708000000,
      "last_used": 1708001000,
      "expires_at": 1715000000
    }
  ],
  "total": 1,
  "page": 1,
  "per_page": 100
}
```

### Revoke Token

```
DELETE /api/v1/tokens/{id}
```

**Response:** 204 No Content.

---

## AI Assistant

Configuring one thing by conversation. Every route belongs to the conversation's
owner and answers 404 to anybody else, administrators included. All four require
authentication and the assistant to be enabled at
`/admin/system/ai-assistant`.

### Get a conversation

```
GET /api/v1/assistant/{conversation_id}
```

Returns the transcript, the proposals, the conversation's limits, and whether it
is read-only. 404 unless the caller owns it.

### Send a message

```
POST /api/v1/assistant/{conversation_id}/message
X-CSRF-Token: <token>
Content-Type: application/json

{"message": "which devices have no owner?"}
```

Returns `text/event-stream`. Each event is a JSON object with a `type`:
`turn_start`, `tool_call`, `tool_result`, `proposal`, `assistant`, `note`,
`done`, `error`. The message is 1 to 4096 characters; the body is capped at
16 KiB. 409 when the conversation is read-only, 429 for the per-person rate
limit or an exhausted token budget (`"category": "token_budget"`).

### Apply or discard a proposal

```
POST /api/v1/assistant/{conversation_id}/proposals/{proposal_id}/apply
POST /api/v1/assistant/{conversation_id}/proposals/{proposal_id}/discard
```

Takes either an `X-CSRF-Token` header with an empty body, or a
`application/x-www-form-urlencoded` body with a `_token` field — the second is
the no-JavaScript path, and it answers 303 back to the conversation page rather
than JSON. Applying is the only thing anywhere that executes a write tool.
409 if the proposal was already resolved, 404 if it is somebody else's.

### Start over

```
POST /api/v1/assistant/{conversation_id}/reset
```

Closes the conversation, discards its outstanding proposals, and opens a fresh
one with a new snapshot. Same two token paths, same two response shapes.

---

## Autocomplete and media

```
GET /api/v1/items/autocomplete?type=article&q=ru&per_page=10
```

Suggestions for a reference field: a page (the first only; at most 50) of
`{"id", "title"}`. `type=category_term` answers category terms for a term
reference field and takes `item_type`, `field`, `item` and `owner`.

Only content is suggested. A reference field whose declared target is a type
of another kind, such as an image field, sends `item_type` (the type the field
is on) and `field` (its machine name), and gets the items of that type the
caller may browse. A `type` of another kind without a field that declares it
answers an empty page.

```
GET /api/v1/media/browse?per_page=24&type=image&q=logo&sort=newest
GET /api/v1/media/browse?per_page=24&type=image&q=logo&sort=newest&after=<next>
```

A page of the media library's files: `id` (the file's), `filename`,
`mime_type`, `size`, `url` (the file's address), `thumbnail_url` and
`created`, and what the media item that owns the file says: `media_id`, `type`
(the media type), `alt` (its alternative text, `""` when it is marked
decorative, `null` when nobody has said) and `decorative`. `alt` and
`decorative` are `null` and `false` for a caller who may not read those fields,
and the four are `null` or `false` for a file no media item owns or whose
media item the caller may not view.

The list is read by cursor. Beside `data`, `total`, `page` (always 1) and
`per_page`, the answer has `next`: pass it as `after` for the page after, and
it is `null` on the last. `page` above 1, or an `offset` above 0, answers 400.
`type` is `image`, `document` or `all`; `q` searches file names; `sort` is
`newest` (the default), `oldest`, `name` or `size`.

Requires a signed-in caller. A holder of `access files` or `administer files`
gets every file; a holder of `access media overview`, `edit any media` or
`administer media` gets the file of every media item, published or not; anyone
else gets the files they uploaded and the files an item they may view
references, on the stages the request reads.

---

## Content locking

Served while `trovato_content_locking` is enabled (it is by default). The item
edit forms take the lock when they open, show another editor's lock, refuse a
save under it (409), and release it after a save; these three endpoints are
what the form's script calls.

```
POST /api/v1/lock/heartbeat
POST /api/v1/lock/break
POST /api/v1/lock/release
X-CSRF-Token: <token>
Content-Type: application/json

{"entity_type": "item", "entity_id": "<uuid>"}
```

Heartbeat extends the caller's own lock by 3 minutes (409 if they do not hold
it); break needs `break content lock`; release frees the caller's own lock at
once and is a no-op, not an error, if they do not hold it (it is what the form
beacons on `pagehide`, so it fires whether or not a save already released the
lock). All three answer `{"lock": "extended" | "broken" | "released",
"csrf_token": "<next token>"}`: CSRF tokens are single use, so the answer
carries the token for the next request.

`release` alone also accepts a form-urlencoded body with a `_token` field
instead of the header, because `navigator.sendBeacon` — which is how the form
sends this one, on `pagehide` — cannot set a custom header.

---

## Dead-letter queue

```
GET  /api/v1/queue/dlq?page=1&per_page=50
POST /api/v1/queue/dlq/{id}/requeue
POST /api/v1/queue/dlq/{id}/delete
```

Requires `administer site`; the two writes also `X-CSRF-Token`. See
[plugin-queue.md](plugin-queue.md#dead-letter-queue-dlq-observability).

---

## Health

```
GET /health
GET /health/live
GET /health/ready
```

**Response to an anonymous caller (200 or 503):**
```json
{
  "status": "healthy"
}
```

- `/health` answers 200 (`healthy`) when Postgres and Redis are reachable, 503
  (`unhealthy`) otherwise.
- `/health/live` answers 200 (`alive`) whenever the process answers, and
  checks nothing else.
- `/health/ready` answers 200 (`ready`) when Postgres and Redis are reachable,
  the schema is migrated, plugins are loaded and the server is not draining,
  503 (`not ready`) otherwise.

A caller on loopback with no forwarding header, or one sending
`Authorization: Bearer $HEALTH_TOKEN`, gets more: `/health` adds `postgres`,
`redis`, the pool statistics and the services report; `/health/ready` adds
`postgres`, `redis` and `draining`; `/health/live` adds nothing. See
[deployment/upgrades.md](deployment/upgrades.md#probes).


---

## CORS

Cross-origin requests are supported. Configure allowed origins via the
`CORS_ALLOWED_ORIGINS` environment variable (comma-separated). Default: `*`
(any origin, no credentials).

When specific origins are configured, `Access-Control-Allow-Credentials: true`
is set, enabling cookie-based auth cross-origin. Bearer tokens work regardless
of CORS origin configuration.

The session cookie's `SameSite` attribute defaults to `Strict`. Set
`COOKIE_SAME_SITE=lax` if you need cookie-based cross-origin authentication.
Bearer tokens (the recommended approach for external frontends) bypass cookies
entirely and work with any `SameSite` setting.
