# Principals: who is acting

**Status:** built (BG95).

Every access decision starts from who is acting. There are three answers, and
the acting principal is never read off an id.

| Principal | What it is | Holds |
|---|---|---|
| `Anonymous` | A visitor who is not signed in. No account. | The `anonymous user` role's grants. |
| `User(id)` | A signed in person, acting as their account. | Their roles' grants, plus the `authenticated user` role. A holder of a role with `is_admin` (an administrator) also bypasses. |
| `System(id)` | Background work: cron, the queue worker, plugin background calls, the command line without `--as`. Acts as the `system` service account. | Only what the `system` role grants. |

`tap::Actor` is the type; `UserContext::actor()` returns it. `UserContext::id`
is the account to bind when a row needs one. For the anonymous visitor it is a
placeholder that is never compared to learn who is acting.

## The anonymous author marker

An anonymous submission still needs an author: `author_id` is a required
reference to `users`. It records the anonymous visitor's placeholder, which
names the retained legacy `anonymous` row, marked `service_kind = 'anonymous'`.
That row is the anonymous author marker: a comment, an item an anonymous
visitor was granted to create, or an upload without an account all name it.
It is a service account, so it never signs in, is never listed as a person,
is never a member, and is never the author of anything for the "own" grants
(only `Actor::User` is). Configuration import never writes it, and the content
importer writes it only as the author of an anonymous comment, as the comment
form does.

## Ownership

There is one ownership question, "is this person the author", and one helper
that answers it (`Actor::is_author`, reached as `UserContext::is_author` and
`ViewerFacts::is_author`). It is false for every actor that is not a signed in
person. The "own" grants, the own unpublished view, the `own` conditions of
group rules (in the single item decision and in the listing SQL alike), the
uploader's access to a file no item references, a comment author's view of
their own pending comment and the own profile all ask it. An anonymous visitor
therefore cannot match as the author of anything, whatever `author_id` a row
carries (B378), and the `system` account is never the author of its own rows
for any of these either.

## Background work bypasses nothing

The administrator is the one bypass of the access order
([`access/decide.rs`](../../crates/kernel/src/access/decide.rs), step 1). The
background principal used to share it, and skipped group rules, the field tier
and file access besides. None of that is true now: the `system` account is
decided like anyone else, from the `system` role's grants:

- item access, and where a group governs an item, group rules (it holds
  `bypass group access` by default, like any role can);
- the field tier: a field a plugin's `tap_field_access` governs is read and
  written only when the role holds what the plugin asks (grant the plugin's
  field permission to the `system` role for a job that writes such a field);
- files: `doc-convert` serves it a file only as the file route would (it
  holds `access files` by default);
- the write gates that ask `user.can(...)` for publishing, promotion,
  authoring, retention, comment mode, editorial transitions and the page
  builder;
- retention: an expired item is deleted, and an expired revision deleted, only
  when the item's own site's `system` role allows it (`delete any content`,
  `delete revisions`); what it does not allow stays.

What the `system` role grants by default is what background work does today:
`access content`, `search content`, `create content`, `view any content`,
`create any content`, `edit any content`, `delete any content`,
`bypass group access`, `publish content`, `administer content`,
`view revisions`, `delete revisions`, `view latest version`,
`set item retention`, `set item comment status`, `use page builder`,
`use filtered_html`, `access files` (background jobs attach files other people
uploaded), the five seeded editorial transitions, and `create <type> content`
for every content type. A job that needs more gets it from the role, visibly.

The `ai_background` and `item_background` manifest capabilities stay separate
from access: they say a plugin may *ask* for background AI or background item
calls; the role says what the account may *do*.

Building the principal costs two statements (the account and its grants).
Background dispatches on the request path (a vote's tap, a ranked gather, a
group event, geocoding, mail and message slots) reuse it from a per tenant
cache that is cleared whenever the permission cache is, so they cost none once
warm.

## The service accounts

Both are real `users` rows with `status = 0` (blocked), no password, and
`users.service_kind` set (`system` or `deleted`). They cannot sign in, cannot be
deleted, cancelled or edited into a person from the admin screens, and the
people list marks them as service accounts. The database refuses to unblock
them, give them a password, clear their marker, or take the `system` role from
the `system` account.

- **`system`** holds the `system` role (a network role). On a site, the site's
  own `system` account acts under the site role `system`, seeded from the
  network role's grants a site role may hold. A `create <type> content` grant
  for every network content type is kept up to date by triggers on `item_type`
  (granted when a type is made, taken when it is deleted). The network
  `system` role cannot be renamed or deleted (configuration import may move it
  to the id its file names); a site's cannot be deleted from the site's roles
  and is never assigned to a person.
- **`deleted user`** owns the content kept from a deleted account: items,
  revisions, comments and files. It replaces "assign to anonymous".

When a person already has the name `system` or `deleted user`, the account
takes the first free name of `system (service)`, `system (service 2)` and so
on. Hosted installs have one pair per tenant (`seed_principals`, run by a
trigger on `tenant` insert and by the migration for every existing tenant). The
BG56 isolation rule holds: an account of one tenant grants nothing on another's
host, so the network `system` account holds nothing on a site
(`services::system_account::context_of`).

## AI calls

`AiCaller::for_context` chooses the budget from the actor: a person their own,
the anonymous visitor the shared anonymous cap
(`AiTokenBudgetService::check_anonymous_budget`), the `system` account the
kernel's own. The usage log records anonymous calls under one bucket key,
`ai_token_budget::ANONYMOUS_USAGE_KEY`, which is not an account and is never
compared to learn who is acting.

## Command line

`services::operator` resolves who a command acts as once: the account `--as`
names (it must be an active person, found on the network) or, without it, the
`system` account. The commands that act on content decide with that account's
access on the item's own site: `item delete` and `item revision-delete` build
the principal inside the item's site scope, so without `--as` it is that site's
`system` account and a network account's grants never reach a site. `stage`
refuses a `--as` account that does not hold `publish stages`. The commands that
administer the install itself (`user`, `site`, `plugin`, `migrate`, `import`,
`config`, and `stage` without `--as`) act with the database access whoever runs
them already has, as before.

Configuration import authors the items and files it writes as the tenant's
`system` account. The content importer writes each record's own author, as the
export recorded it, and refuses the nil id except as an anonymous comment's
author marker: a record from before this change names the account that now
holds that content instead.

## Migration

`20261231003201_principals.sql` adds `users.service_kind`, the `system` role,
both accounts per tenant, and moves every row authored by the nil id: an item
with no revision at all was written by configuration import (it writes none)
and goes to `system`; everything else goes to `deleted user`. It stops, and
changes nothing, when a person holds a role named `system` on the network or
on a site: that role would otherwise gain what background work needs. The nil
`anonymous` account row stays one release, for the previous release, which
still writes it (expand, then contract); it is marked
`service_kind = 'anonymous'` so every query that leaves service accounts out
leaves it out too. `20261231003202_service_account_protection.sql` adds the
database guards above.

## Follow ups

- The OAuth client credentials identifier (`services/oauth.rs`) is a sentinel
  id that should become a service account on this model.
- Group creation asks once whether its creator is a service account when the
  group type makes the creator a member (`GroupService::create_group`); the
  question goes away with the legacy anonymous row.
- The checks that refuse the legacy anonymous row as a *target* by its id (a
  group member, a site owner, an imported membership or invitation) become
  `service_kind` checks when the row is dropped.

## Where the nil id still appears in `crates/kernel/src`

None of these decides who is acting. Each is listed so it is not mistaken for one.

- The anonymous author marker: `tap/request_state.rs` `ANONYMOUS_PLACEHOLDER`
  (the anonymous visitor's `UserContext::id`), and SQL that reaches the
  retained row in `tenant_scope.rs`, `routes/install.rs`, `services/install.rs`,
  `generate.rs` and `generate/demo.rs`.
- A target, not an actor, refused for being the legacy anonymous row:
  `group/service.rs` (`add_member`), `import/group.rs` (memberships and
  invitations), `import/mod.rs` (`require_user`), `services/tenant_service.rs`
  (a site owner).
- A record's optional id where nil means "none": `host/item.rs` (a save with no
  item id), `import/group.rs` (no owner, no inviter), `import/mod.rs`
  (`require_id`), `tools/principal.rs` (no token id).
- Placeholders that are not user ids: claim cursors and tenant defaults in
  `background_fair.rs`, `cron/mod.rs`, `timer/mod.rs`, `import/job.rs` and
  `services/data_export.rs`; no match placeholders in
  `gather/gather_service.rs`, `gather/query_builder.rs` and
  `routes/comment.rs`; a refusal's empty id in `services/tenant_service.rs`;
  the template event's account id in `generate.rs` and `generate/demo.rs`; and
  the anonymous AI usage bucket in `services/ai_token_budget.rs` and
  `services/ai_provider.rs`.
- Test modules, and comments.
