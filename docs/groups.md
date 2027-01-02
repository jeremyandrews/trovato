# Groups

A group gathers users and content: a team, a club, a project, a course. Its
members get permissions inside it that the site does not give them
elsewhere, and its content can be hidden from everyone who is not a member.

This page covers the schema, the roles and the one access rule (B298a), every
listing honouring that rule inside its query with each viewer's grants cached
(B298b), and the membership flows, the group pages, the admin screens and the
plugin host calls (B298c).

## Concepts

**A group type is config.** It names:

| Setting | Meaning |
|---|---|
| `machine_name`, `label` | The type, and the item type of its groups |
| `visibility` | `public` or `private` (see below) |
| `join_policy` | `open`, `request`, `invite` or `closed`; see "Joining and leaving" |
| `invite_expiry_days` | How long an invitation stays open, 1 to 365; 14 by default |
| `creator_membership`, `creator_roles` | Whether the user who creates a group becomes its first active member, and which individual roles they get |
| `content_types` | Which item types its groups may hold, each with a `cardinality`: how many groups of this type one item may be in (default 1) |
| `max_members` | The most active members one group may have; none by default |
| `path_key` | The path segment its group pages will use |
| `governs` | Which of `view`, `update` and `delete` its rules decide; all three by default |
| `roles` | Its group roles (below) |

Saving a group type whose item type does not exist creates a plain item type
of that name. A group type saved on the main site is seen by every site, so each
site gets its own copy of that item type and of the content types the group type
lists, unless it has one; it is refused when a site wrote an item type of the
group type's name itself. A group type cannot list another group type as content: groups
do not nest. A content type cannot be dropped from a group type while items of
that type are still in its groups.

**A group is an item** whose type is a group type, so it has fields,
revisions, URL aliases, search and templates like any other item.

**Membership and grouped content are relationships.** One table holds both:
a member is a relationship of kind `member` to a user, in state `active`,
`pending` or `invited`; grouped content is a relationship of kind `content` to
an item. Only an `active` member is an insider: a pending or invited member
is still an outsider.
A member must be an existing user: adding an id with no `users` row is
refused, since no user deletion would ever remove that membership.

**Adding or removing an item never re-saves it.** Its row, its `changed`
time and its revisions stay as they were. The relationship and the group's
counts are written in one transaction; then the item's cached copy and cache
tags are invalidated, `tap_group_relationship` fires, and
`tap_item_update_index` lets search indexers refresh the item.

## Roles in three scopes

Every role belongs to one group type and has one scope:

- **Outsider**: applies to a site user who is not an active member of the
  group, anonymous visitors included, when they hold one of the role's
  mapped site roles (by machine name: `anonymous`, `authenticated`, or any other role's).
  A name from before machine names (`authenticated user`) is stored as the
  machine name it means when the type is saved.
  A visitor who is not signed in holds `anonymous` and no other site
  role.
- **Insider**: applies to an active member holding one of its mapped site
  roles.
- **Individual**: assigned to one member in one group.

Permissions are additive; there are no deny rules. A role marked `admin`
holds every group permission in its scope.

**Nobody holds less than the anonymous visitor (B485a).** In a type that is
not private, what the type's outsider roles mapped from `anonymous` grant
is a floor every viewer holds in every group of the type: a signed in user, a
pending or invited member and an active member alike, whatever their other
roles there. Signing in or joining never hides a group or its content that the
anonymous visitor can see. The item check and every listing read the floor
from the one rule (`anonymous_floor_has` in `crates/kernel/src/access/decide.rs`),
and the Lean model proves it (`role_floor`, `group_floor`). A private type has
no floor: its outsiders, the anonymous visitor included, get nothing, so there
is nothing to lift its members or signed in users to.

| Group permission | What it allows |
|---|---|
| `view group` | View the published group item |
| `view unpublished group` | View the unpublished group item |
| `update group`, `delete group` | Edit or delete the group item |
| `view content` | View published items in the group |
| `view unpublished content` | View unpublished items in the group |
| `view own unpublished content` | View one's own unpublished items in the group |
| `update any content`, `update own content` | Edit items in the group |
| `delete any content`, `delete own content` | Delete items in the group |
| `administer members` | Add, approve, reject, invite and remove members, and set their roles |
| `create content` | Create items in the group and put existing items in it |

"Own" means the signed in viewer authored the item; the anonymous visitor
owns nothing.

## The rule

- An item in no group is decided by site access, exactly as before.
- Once an item is in a group whose type governs the operation, **group
  permissions decide it** (default deny). It is allowed when at least one
  such group grants the operation to the viewer in their scope there. Site
  permissions such as `edit any content` do not reach into the group.
- An operation the type does not govern falls back to site access.
- The group item itself is decided by its own type's rules: `view group` and
  the others above.
- In a **private** type, outsiders get nothing, whatever their mapped roles
  say, for the group item and for its content.
- The site permission **`bypass group access`** exempts its holder from
  group rules: a group's Deny no longer refuses them, and the site rules
  decide instead, but what a group role grants them still counts (B480). A
  site administrator and the kernel's background principal skip group rules
  altogether, and the migration grants the permission to every role holding
  `administer site`.

The kernel's edit form says `edit` for an update; group rules read it as
`update`.

## One rule source, two outputs

The same Rust code (`group::rules`) answers both questions:

1. **The item check.** `ItemService::check_access` asks the rule before the
   published fast path, so a private group's published item is not public.
   Every item page, edit form and delete goes through it.
2. **The SQL predicate.** Gather adds the rule to its query, so grouped rows
   the viewer may not see are never fetched, and a listing where most
   candidates are hidden fills its pages. The post fetch `check_access` pass
   stays, as defence in depth, and reads the group facts for a whole window
   in one query.

`group_access_agreement_test` runs a matrix of users, items and operations
over three group types and fails on any cell where the check, the predicate
or a real Gather query disagree.

For a viewer `U`, a public type `team` holding `article` items, an outsider
role granting `view group` and `view content`, an insider role adding
`view own unpublished content`, and an individual role `editor` granting
`view unpublished content`, the view predicate is:

```sql
(
  (item.type NOT IN ('article')
   OR NOT EXISTS (SELECT 1 FROM group_relationship gc JOIN item g ON g.id = gc.group_id
                  WHERE gc.kind = 'content' AND gc.target_type = 'item'
                    AND gc.target_id = item.id AND g.type IN ('team'))
   OR EXISTS (SELECT 1 FROM group_relationship gc JOIN item g ON g.id = gc.group_id
              LEFT JOIN group_relationship gm ON gm.group_id = gc.group_id
                   AND gm.kind = 'member' AND gm.target_type = 'user'
                   AND gm.target_id = 'U'::uuid AND gm.state = 'active'
              WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = item.id
                AND g.type IN ('team')
                AND (  (item.status = 1
                        AND ((gm.id IS NULL AND g.type IN ('team'))
                          OR (gm.id IS NOT NULL AND g.type IN ('team'))))
                    OR (item.status <> 1
                        AND (gm.id IS NOT NULL AND EXISTS (
                              SELECT 1 FROM group_membership_role r
                              WHERE r.relationship_id = gm.id
                                AND (g.type || '/' || r.role) IN ('team/editor'))))
                    OR (item.status <> 1 AND item.author_id = 'U'::uuid
                        AND (gm.id IS NOT NULL AND g.type IN ('team'))))))
  AND
  (item.type NOT IN ('team')
   OR EXISTS (SELECT 1 FROM item g
              LEFT JOIN group_relationship gm ON gm.group_id = g.id
                   AND gm.kind = 'member' AND gm.target_type = 'user'
                   AND gm.target_id = 'U'::uuid AND gm.state = 'active'
              WHERE g.id = item.id
                AND (item.status = 1
                     AND ((gm.id IS NULL AND g.type IN ('team'))
                       OR (gm.id IS NOT NULL AND g.type IN ('team'))))))
)
```

The first half governs grouped content, the second the group items. The
rule source builds it with every name and the viewer's id as values, never
pasted into the text; Gather renders its whole query to one string, so those
values reach PostgreSQL as escaped literals, written in as above, which is
also what `GroupService::access_predicate` returns. Every
list in it (the governing types, the types whose outsider or insider roles
grant a permission, the individual roles that grant it) is computed in Rust
from the configuration and the viewer's site roles. Nothing per membership is
inlined: a user in 2,000 groups gets the same predicate as a user in one.

Cost:

- A site with no group types runs exactly the SQL it ran before, and the
  item check makes no query. Each server loads the group types at startup,
  after a change, and with the content types' periodic reload; no request
  reads them from the database.
- A gather over item types no group type governs gets no predicate, and
  reads no grants.
- A listing over governed types reads the signed in viewer's grants from
  Redis: two round trips, and one query on a miss (see the grant cache
  below).
- A listing of 50 grouped items makes the same number of queries as a listing
  of 50 ungrouped items of a governed type (7 in `group_test`).
- An item check on a governed type costs one query; a page of Gather rows
  costs one per window, on Gather's own connection.
- A Gather that narrows an anonymous visitor to published rows does not do so
  when a group grants that visitor unpublished items, so the listing shows
  what the item page allows.

## Where group access applies

Every surface that lists items puts the one SQL predicate inside its own
query, so a grouped item the viewer may not see is never fetched, never
counted and never quoted in a snippet:

| Surface | What it lists, for whom |
|---|---|
| Item pages, edit and delete forms | The item check, `check_access` (B298a) |
| Gather | Its rows, for the viewer (B298a) |
| Search: `/search`, `GET /api/v1/search`, the AI chat retrieval, the MCP search tool | `ItemService::search_visibility` carries the viewer's predicate into both the count and the page statement, so the total counts what the page shows; a group that grants the viewer an unpublished item makes it findable, as the item page shows it |
| The Pagefind export and the native search index | Built as the anonymous visitor: published Live items their predicate admits |
| `GET /api/v1/items`, `GET /api/v1/items/{type}`, the MCP `list_items` tool | Published items (every status for a site administrator) the predicate admits; `total` is the query's count |
| `GET /api/v1/items/autocomplete` | Published items of the type the predicate admits |
| `/sitemap.xml` and its item chunks | Published Live items an anonymous outsider may view: private group content, and content a group shows only to members, is not listed ([the sitemap](sitemap.md)) |

There is no plugin search host call: `search-index-enqueue` only queues
items for the static index, which the export above builds. The plugin item
host calls (`query-items`) still drop grouped items after their query
through `check_access`.

Search has a status rule of its own: published rows and, with the right
site permission, the viewer's own drafts. It applies that rule to ungrouped
rows only. A governed row is decided by the group rule alone, exactly as the
item check decides it, so a draft a group grants the viewer is found. When no
group grants the viewer an unpublished item, the predicate is simply added to
the status rule. The REST lists (for anyone but a site administrator), the
autocomplete, the sitemap and the static export list published rows only,
grouped or not: a draft a group grants is reached through its own page.

The sitemap asks the item check about each candidate when the anonymous role
lacks `access content`, as the static export does, so it never names an
address the visitor would be refused. When the role holds it, the query is
the whole answer: an ungrouped published Live item is decided by that
permission alone.

A change to a group type (saving or deleting it) queues its groups and the
items in them for the static index, after the new rules are loaded, so a
type made private leaves the published index at the next drain.

`group_access_agreement_test` checks every surface above against the item
check over the same matrix of users and items, including each search
total; `group_listing_leak_test` proves a private group's item never reaches
an outsider or a pending member through any of them.

A site with no group types, a viewer who bypasses group rules, and a listing
of item types no group type governs run exactly the SQL they ran before
groups; unit tests pin those statements.

### The grant cache

What the predicate needs from each group type is computed per viewer and
kept in the shared cache, Redis, one entry per viewer and type: whether the
type's outsider roles grant each permission, whether its insider roles do and
the viewer is an active member of one of its groups, and which of its
individual roles grant it among those the viewer holds. The entry also holds
the distinct individual roles the viewer holds in the type and a digest of
their memberships there, so its size does not grow with the number of groups.
The insider and individual lists are narrowed to what the viewer holds, which
drops whole branches of the predicate for a viewer who is in no group of a
type. Group ids never reach the SQL: a viewer in 2,000 groups gets a
predicate the size of one in one.

An entry's key carries everything it was computed from:
`group:grants:{user}:{type}:{hash}:{user epoch}:{type epoch}`, and on a
site in `host` mode `group:grants:site:{site}:{user}:...` (see "Groups
inside a site"). The hash
covers the type's config, the viewer's site roles and the revision of the
rule that computed the entry, so a release that changes what the grants mean
never reads an entry the previous one wrote. The epochs are two
small keys of their own:

- the **user epoch** is replaced when that user joins, leaves, changes
  membership state or has their individual roles changed, and when a group
  is created with them as its first member. No other user's entries move.
- the **type epoch** is replaced when the type is saved or deleted, and when
  one of its groups is deleted. Every user's entries in other types stay.

A listing over governed types reads the epochs in one round trip and its
entries in a second. The types missing are computed from one query for the
viewer's standing in them, and stored under the epochs read first. A change
that commits while that query runs has already moved an epoch, so the stale
entry is written under a key no later listing asks for. Entries live an
hour and epochs a week; nothing collects per user tag sets, and nothing is
invalidated site wide. The anonymous visitor is nobody's member: their grants
cover the one operation asked for, cost no query and are not cached. A cache
that cannot be reached is a miss.

## Schema

| Table | Columns |
|---|---|
| `group_type` | `machine_name`, `label`, `config` (the settings above, as JSON), `created`, `changed`, `tenant_id` (the site that owns it, NULL for the main site); the machine name is unique within each site's types |
| `group_relationship` | `id`, `group_id` (the group item), `kind` (`member` or `content`), `target_type` (`user` or `item`), `target_id`, `owner_id`, `state` (`active`, `pending`, `invited`), `created`, `data` (JSON), `tenant_id` (the group's site); unique on group, kind, target type and target |
| `group_membership_role` | `relationship_id`, `role`: the individual roles of one membership |
| `group_stats` | `group_id` (key), `member_count` (active members), `content_count`, `last_activity`; every change moves the counts by what it added or removed, so a write costs the same in a group of any size |

A group is created with its counts and its creator's membership in the
item's own transaction, whichever way it is created: the item form, the API and
its tools, a plugin's `save-item`, a clone, or `GroupService::create_group`. The
creator is the signed in person who creates it, even when they name someone else
as its author. A group has its counts and no member when its type turns
`creator_membership` off, and when a background task or another service account
creates it. An import writes the memberships in its records and adds none. The
creator's membership is announced to `tap_group_relationship` once, with the
action `create`, after `tap_item_insert`. Changing a group type and adding content to its
groups are serialized on the stored type, so a content type cannot be dropped
while an item of it is being added.

Deleting a group item deletes its relationships, roles and counts. Deleting
an item or a user removes it from every group and corrects the counts, in
the same transaction. Deleting a group type removes its groups' memberships,
content and counts, so their items fall back to site access; the group items
stay, as items of their item type.

## Joining and leaving

The group service runs every flow in one transaction that holds the group's
row, so the state it reads cannot change under it. A flow changes a membership
only from the state it expects, so two answers to one request or invitation
(two approvals, an approval against a rejection, an accept against a decline)
have exactly one winner; the other gets a typed refusal (`NotPending`,
`NotInvited`) and changes nothing. `max_members` is checked under the same lock
on every path that makes a member active: joining, approving, accepting and an
administrator's addition.

| Policy | Member | Group administrator |
|---|---|---|
| `open` | `join`, `leave` | add, remove |
| `request` | `request` (a `pending` membership), withdraw with `leave` | `approve`, `reject`, add, remove |
| `invite` | `accept` or `decline` an `invited` membership | `invite` by user name or email, add, remove |
| `closed` | `leave` | add, remove |

An administrator is a member whose individual role grants `administer members`
(an `admin` role grants every permission), a site administrator, or a user
holding `bypass group access`. A pending or invited member is an outsider until
active, as before. A **private** group is never joined or requested by a
visitor: it is joined by invitation or by an administrator, because a visitor
cannot see it.

An invitation records when it expires and who sent it in the membership's
`data`. Past its expiry it is not listed, it cannot be accepted (the refusal
removes it), and the cron run deletes the lapsed ones (`GroupService::sweep_invitations`,
the task `expire_group_invitations`, at most 500 at a time and repeated within the
task's time allowance, so a backlog clears over a few ticks)
with a `delete` event whose action is `expire`, run in the scope of the group's own
site. An invitation names an existing account and stores no address of its own, and
an invitation by email only looks the account up, so deleting the invitation removes
the membership record and never touches the account. The notification mail that
went with it is an ordinary message in the mail outbox, kept under the mail
retention windows (see the data retention page), not removed by the sweep. Inviting
again renews it.

Every flow that tells someone queues its mail through the kernel mail queue, in
the flow's own transaction, so a flow that rolls back sends nothing: a request
mails the group's administrators (active members holding an individual role
that grants `administer members`, at most 20), an approval, a rejection and an
invitation mail the user. Without SMTP configured nothing is queued.

An item created in a group (`create_content_as`) and its relationship are one
transaction: a save that fails leaves no relationship, and a relationship that
fails leaves no item.

## Pages

The `trovato_groups` plugin serves the pages, none of which needs JavaScript:

| Path | What it is |
|---|---|
| `/groups` | The directory: the groups the viewer may see, by type, with counts |
| `/my-groups` | The viewer's groups, their invitations (accept, decline) and their requests (withdraw) |
| `/group/<id>`, `/content`, `/members` | A group's tabs. The members tab lists roles and states, pages at 25, and shows an administrator the approve, reject, remove, roles and invite controls |
| `POST /group/<id>/action` | Every button: a plain form carrying the page's CSRF token |
| `/admin/structure/group-types` | Group types: add one, edit its settings (visibility, join policy, member limit, invitation lifetime) |
| `/admin/structure/group-types/<type>/roles` | What each role of a type may do |
| `/admin/structure/group-types/<type>/delete` | Delete a type that no group uses, after a question |

The administration needs the permission `administer group types` on the
main site and a single site. On a site's own host it needs `administer site
group types` instead, which the site's `owner` role holds: there the screens
list, add, edit and delete the site's own types and their roles, the copies the
site was given among them. Another site's type, the main site's too, shows as not
found, and a new type of a name one of the site's item types has is refused as a
name clash. `administer group types`
is network only and opens nothing on a site's host. The
directory and "My groups" are served from the item API and the group host
calls, which apply the same access rule as every other listing, rather than
from stored Gather definitions.

## Plugins

A plugin that declares the `group-api` host interface reads and changes
membership as the acting user, and the group's rules decide every call. From
`tap_cron` and `tap_queue_worker` the acting user is the background principal,
which reads as itself and may change no membership:

| Call | What it does |
|---|---|
| `is-member`, `member-roles`, `has-permission` | The user's standing in a group |
| `allows` | Whether the groups an item is in, or the group it is, let the user `view`, `update` or `delete` it, by their rules alone: yes where none governs the operation, no for an item that is not there. It asks no plugin, so a `tap_item_access` handler may call it, where every `item-api` call is refused |
| `my-groups`, `group-members` | Paged lists (at most 100 a page; a reply too large for the caller's buffer is `-103`, never cut short). `group-members` lists active members, and everyone to a user who may administer members |
| `add-relationship`, `remove-relationship` | `{kind: "member" or "content", target_id, op?, roles?, name_or_email?, create?}`. A member relationship for the acting user is a join or a request by the group's policy, or, with `op` `accept`, an acceptance (joining an `open` group one is already in, as its creator is, changes nothing and answers `join`); for another user an addition (by `target_id`, or with `op` `add` by `name_or_email`), an invitation, an approval, a rejection or a role change; for content a placement, or a creation with `create`. Removing one's own membership with `op` `decline`, `withdraw` or `leave` ends it only while it is an invitation, a request or an active membership, so a stale form cannot end one that changed; without `op` it ends it in any state. A background principal gets `-112` from both calls |
| `group-info` | The group, its policy, the user's standing and what they may do; refused to a user who may not view the group |
| `group-directory` | `type-name`: the directory as the user sees it on the current site: the site's own group types, by label, with `machine_name`, `label`, `join_policy`, `visibility` and `groups`. `groups` is filled for the type named, or for every type when the name is empty, and is empty for the others, so a name of no type gives the types alone. A type's groups are those the user may view among its first 100 published groups (the limit is on the candidates, before access), each with `group_id`, `title`, `member_count` and `content_count`. The groups are decided by the item check and their counts read once a type. A reply too large for the caller's buffer is `-103`, never cut short, so a caller whose whole directory overflows asks again a type at a time; a background principal gets `-112` |
| `group-types`, `save-group-type`, `delete-group-type` | Read, save and delete the group types of the site, for a user holding `administer group types` (on a site's own host `administer site group types`). A type with groups is not deleted (`-113`) |

Refusals are `-110` invalid, `-111` not found, `-112` denied, `-113` conflict
(the join policy or the membership's state; saving a new group type on a site, a
name one of its item types has; deleting a group type, a group that uses it)
and `-114` the group is full.
`tap_group_relationship` now carries an `action` as well as the `event`:
`create`, `add`, `remove`, `join`, `leave`, `request`, `approve`, `reject`,
`invite`, `accept`, `decline`, `expire`, `role_change`, `content_add` or
`content_remove`.

## Field tiers per group

A field can be shown or hidden by the roles a viewer holds in the groups that
hold the item, so one person can see more on one group's items than on
another's. A site builder does this with a plugin that implements
`tap_field_access`; the stock reference plugin `trovato_field_access_ref`
does it from its `field_rules` variable.

For every decision about a real item the kernel sends the plugin an `item`
block: the groups holding the item (and the item itself when it is a group),
each with the group's type, whether the viewer is an active member and every
role of the type the viewer holds there. The roles follow the item access rule:
the type's anonymous floor (nothing in a private type), the outsider roles
mapped from the viewer's site roles when they are not an active member, and
as an active member the insider roles mapped from their site roles and the
individual roles assigned to them. Because the floor is part of everyone's
roles, a signed in person who belongs to nothing holds at least what an
anonymous visitor holds on an item the anonymous visitor may view, so a field
open to anonymous is open to them. They also hold any outsider role mapped
from their own site roles, so a field that needs such a role is visible to them
and hidden from anonymous; for rules that name only roles the floor grants, the
tiers are equal.

A travel site whose trips are groups: type `trip` has the individual roles
`family` and `crew`, and a `trip_day` item holds a `public_note`, a
`family_note` and a `private_note`. With the reference plugin enabled:

```json
{
  "group_role_rules": {
    "trip_day": {
      "family_note": ["trip/family", "trip/crew"],
      "private_note": ["trip/crew"]
    }
  }
}
```

stored as the plugin variable `field_rules`. Someone who is `crew` on trip A
and `family` on trip B sees all three notes on a day of A and only the public
and family notes on a day of B. A signed in person who belongs to neither, and
an anonymous visitor, see the public note on both. The same tier holds on the
item page, `GET /api/v1/item/<id>`, Gather listings, search snippets, the MCP
`item_get` tool, the edit form, and the save, which refuses a change to a
field the viewer's roles in the item's own groups do not allow.

A rule that needs a group role denies when the item is in no group, and when
the group facts cannot be read (the plugin then sees `groups: []`). A decision
about a type alone, with no item (a create form outside any group), carries no
block, so such a rule denies there; a create made inside a group sends that
group as `relation: "content"`.

## Groups inside a site

In `host` mode (hosted tenancy, `docs/design/hosted-tenancy.md`) groups work
inside each site as they do on a single site, and nothing on one site can
join, count, list or reason about another site's group or grouped item.

- **Types per site.** Every site has its own group types and uses no other.
  Another site cannot list, read or create a group of one, and may own a type of
  the same machine name with its own settings, which its own groups follow. A type
  saved on the main site, from the CLI or on a single site is the main site's
  (`group_type.tenant_id` NULL). It is a template as well: a new site starts with a
  copy of each, and `trovato site adopt-template <site> group_type <name>` gives one
  to a site that is there already, with the item types the group type names that the
  site lacks. The copy is the site's from then on: its owner changes and deletes it,
  and a change on the main site does not reach it. `--replace` makes it as the main
  site's is now. A site's
  own type gets the site's own item type, and a new one whose name an item type of
  the site has is refused with the same name clash item
  types give. Deleting a site deletes its types.
- **Relationships on the group's site.** A group is an item, so it is its
  site's. Every write locks the group under the request's site filter
  (`GroupService::lock_group_on_site`, the one check every path uses), so
  another site's group is refused exactly as a missing one is. An item put
  in a group, or created into one, must be on the group's site, or it is
  refused exactly as a missing item is. A member is any user (readers join
  groups whether or not they belong to the site), and the membership is
  stored on the group's site (`group_relationship.tenant_id`). A trigger
  holds the table to the same rule whatever writes it: a relationship is on
  its group's site and a grouped item on that site too.
- **Counts and lists per site.** A group's counts, the members list, a
  user's "my groups" and the groups of an item read the request's site only.
- **Caches per site.** A grant entry computed on a site is keyed by the site
  and computed from the viewer's memberships of that site's groups alone; a
  site type's epoch names its site. The epoch of the main site's types, and every key on
  a single site and the main site, are the keys they were, so a single
  site's cache behaves exactly as before. The user epoch stays per user: a
  membership change on any site retires that user's entries on every site.
- **The site first.** Every listing that carries the group predicate
  (Gather, search, the sitemap) puts the site filter before it. The site
  filter is the wall and group rules only narrow what it admits: failing
  closed, a group rule never has to hide another site's row.
- **Roles.** Group role mapping and `bypass group access` read the
  viewer's roles on the current site: their network wide roles plus the
  roles they hold on that site (hosted tenancy part 8). A type on a site
  whose outsider or insider role maps to `author` admits that site's
  authors, and an author of another site is not one there. A site's owner
  holds `bypass group access` on their site and not on any other. The rule
  itself is unchanged: it reads the site role names and permissions of the
  viewer it is given, which are the site's.
- **Plugins.** A plugin's own SQL over `group_type` and `group_relationship`
  is scoped to the site on a site host, as over every per site table, and
  over `group_stats` and `group_membership_role`, which carry no site column
  of their own, it is refused; the `group-api` host calls answer per site.
  The `trovato_groups` directory reads `group-directory`, so a site's
  `/groups` lists the site's own types and its groups of the network's types
  with their counts, and the main site's lists the network's types only. A
  group's content tab reads `group_relationship` with its own SQL, which the
  site scope narrows to the group's site, and pages it at 25.

## Known limits

- `tap_item_access` is not asked about a governed grouped item: the group
  decides it.
- The plugin item host call `query-items` drops a grouped item the viewer may
  not see through `check_access`, after its query, so its pages can come up
  short.
- The directory and "My groups" are not stored Gather definitions, My groups pages at 50 memberships, the directory lists those the viewer may view among the first 100 published groups of each type (a viewable group past the first 100 is not listed), no group type has its own invitation sweep schedule (the cron run sweeps every site's lapsed invitations, at most 500 a call and repeated within the task's allowance; until it does, a lapsed invitation is hidden and replaced on use), and the
  `follow_group` flag is not registered: the site has no flags to register it
  with.
- A deleted user's cached grants are not retired; nobody can sign in as
  them, and the entries expire within the hour.

## Import and export

`trovato import` takes group types, memberships, open invitations and content
relationships, and `trovato export groups` writes them (`docs/design/import.md`,
"Groups"; `docs/migrating-a-site.md` for a worked example and the mapping from
Drupal Group and Organic Groups).
