# Principals: who is acting

**Status:** built (BG95).

Every access decision starts from who is acting. There are three answers, and
the acting principal is never read off an id.

| Principal | What it is | Holds |
|---|---|---|
| `Anonymous` | A visitor who is not signed in. No account. | The `anonymous user` role's grants. |
| `User(id)` | A signed in person, acting as their account. | Their roles' grants, plus the `authenticated user` role. An administrator (`users.is_admin`) also bypasses. |
| `System(id)` | Background work: cron, the queue worker, plugin background calls, the command line without `--as`. Acts as the `system` service account. | Only what the `system` role grants. |

`tap::Actor` is the type; `UserContext::actor()` returns it. `UserContext::id`
is the account to bind when a row needs one, and for the anonymous visitor it
is a placeholder that names no account and is never stored or compared.

## Ownership

There is one ownership question, "is this person the author", and one helper
that answers it (`Actor::is_author`, reached as `UserContext::is_author` and
`ViewerFacts::is_author`). It is false for every actor that is not a signed in
person. The "own" grants, the own unpublished view and the `own` conditions of
group rules all ask it. An anonymous visitor therefore cannot match as the
author of anything, whatever `author_id` a row carries (B378), and the system
account is never the author of its own rows for the purpose of the "own"
grants either.

## Background work bypasses nothing

The administrator is the one bypass of the access order
([`access/decide.rs`](../../crates/kernel/src/access/decide.rs), step 1). The
background principal used to share it, and skipped group rules besides.
Neither is true now: the `system` account is decided like anyone else, from the
`system` role's grants and, where a group governs an item, from group rules
(it holds `bypass group access` by default, like any role can). The gates that
ask `user.can(...)` for publishing, promotion, authoring, retention, comment
mode, editorial transitions and the page builder no longer wave background
through; the `system` role holds those permissions.

What the `system` role grants by default is what background work does today:
`access content`, `search content`, `create content`, `view any content`,
`create any content`, `edit any content`, `delete any content`,
`bypass group access`, `publish content`, `administer content`,
`view revisions`, `delete revisions`, `view latest version`,
`set item retention`, `set item comment status`, `use page builder`, `use filtered_html`, `access files` (background jobs attach files other people uploaded) and the
five seeded editorial transitions. A job that needs more gets it from the
role, visibly.

Two things stay separate from access, and are unchanged. The `ai_background`
and `item_background` manifest capabilities say a plugin may *ask* for
background AI or background item calls; the role says what the account may
*do*. And the field level access tier keeps its own allowance for the
background principal (follow up: grant it through field rules too).

## The service accounts

Both are real `users` rows with `status = 0` (blocked), no password, and
`users.service_kind` set (`system` or `deleted`). They cannot sign in and cannot
be deleted from the admin screen, and the people list marks them as service
accounts.

- **`system`** holds the `system` role (a network role). On a blog, the blog's own
  `system` account acts under the blog role `system@<blog>`, seeded from the
  network role's grants a blog role may hold, and a `create <type> content` grant
  for every content type (kept up to date by a trigger on new types).
- **`deleted user`** owns the content kept from a deleted account: items,
  revisions, comments and files. It replaces "assign to anonymous".

Hosted installs have one pair per tenant (`seed_principals`, run by a trigger
on `tenant` insert and by the migration for every existing tenant). The
BG56 isolation rule holds: an account of one tenant grants nothing on another's
host, so the network `system` account holds nothing on a blog
(`services::system_account::context_of`).

## Command line

`trovato <command>` runs as the `system` account. `--as <user>` runs it as
that account with exactly the access its roles grant (and the administrator
bypass if the account is one). A blocked account or a service account cannot be
named. Config import and the importer author items as the account running them.

## Migration

`20261231003101_principals.sql` adds `users.service_kind`, the `system` role,
both accounts per tenant, and moves every row authored by the nil id: an item
with no revision at all was written by configuration import (it writes none)
and goes to `system`; everything else goes to `deleted user`. The nil
`anonymous` account row stays one release, for the previous release, which
still writes it (expand, then contract); it is marked `service_kind = 'anonymous'`
so every query that leaves service accounts out leaves it out too. A later release drops the row and
`ANONYMOUS_USER_ID`'s last SQL mentions in `tenant_scope`.

## Follow ups

- The OAuth client credentials identifier (`services/oauth.rs`) is a sentinel
  id that should become a service account on this model.
- Field level access: the four `is_background` skips in `content/item_service.rs`.
- Anonymous submissions that need an author marker (none exist today).

## Where the nil id still appears in `crates/kernel/src`

None of these decides who is acting. Each is listed so it is not mistaken for one.

- `tap/request_state.rs` `ANONYMOUS_PLACEHOLDER`: the `UserContext::id` of the
  anonymous visitor, a value to bind that names no account and is never compared.
- `tenant_scope.rs` and `import/mod.rs` SQL, `generate.rs`, `routes/install.rs`,
  `services/install.rs`: the retained legacy `anonymous` account row, kept one
  release for the previous release. It is marked `service_kind = 'anonymous'`.
- `services/ai_provider.rs`, `services/ai_token_budget.rs`, `services/audit.rs`,
  `host/item.rs`, `routes/admin_search_index.rs`, `group/service.rs`,
  `import/group.rs`, `import/mod.rs`: a nil id inside a stored or imported
  record read as "none". Follow up: make these `Option`.
- `gather/gather_service.rs`, `gather/query_builder.rs`: no match placeholders
  for an empty list, a missing item and a missing stage.
- `generate.rs`, `generate/demo.rs`: the event template's account id, replaced
  per account.
- `services/oauth.rs`: the client credentials identifier, a follow up.
