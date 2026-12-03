# Groups

A group gathers users and content: a team, a club, a project, a course. Its
members get permissions inside it that the site does not give them
elsewhere, and its content can be hidden from everyone who is not a member.

This page covers the first two parts of groups: the schema, the roles and
the one access rule (B298a), and every listing honouring that rule inside its
query, with each viewer's grants cached (B298b). Joining, invitations,
requests, the group pages and the admin screens come later (B298c); until
then groups are managed through the kernel's `GroupService`.

## Concepts

**A group type is config.** It names:

| Setting | Meaning |
|---|---|
| `machine_name`, `label` | The type, and the item type of its groups |
| `visibility` | `public` or `private` (see below) |
| `join_policy` | `open`, `request`, `invite` or `closed`; stored now, the flows come in B298c |
| `creator_membership`, `creator_roles` | Whether the user who creates a group becomes its first active member, and which individual roles they get |
| `content_types` | Which item types its groups may hold, each with a `cardinality`: how many groups of this type one item may be in (default 1) |
| `max_members` | The most active members one group may have; none by default |
| `path_key` | The path segment its group pages will use |
| `governs` | Which of `view`, `update` and `delete` its rules decide; all three by default |
| `roles` | Its group roles (below) |

Saving a group type whose item type does not exist creates a plain item type
of that name. A group type cannot list another group type as content: groups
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
  mapped site roles (`anonymous user`, `authenticated user`, or any other).
- **Insider**: applies to an active member holding one of its mapped site
  roles.
- **Individual**: assigned to one member in one group.

Permissions are additive; there are no deny rules. A role marked `admin`
holds every group permission in its scope.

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
| `administer members` | Reserved for the membership flows of B298c |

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
- The site permission **`bypass group access`** skips group rules. A site
  administrator holds it implicitly, and the migration grants it to every
  role holding `administer site`.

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
| `/sitemap.xml` | Published Live items an anonymous outsider may view: private group content, and content a group shows only to members, is not listed |

There is no plugin search host call: `search-index-enqueue` only queues
items for the static index, which the export above builds. The plugin item
host calls (`query-items`) still drop grouped items after their query
through `check_access`; they move in B298c.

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
`group:grants:{user}:{type}:{hash}:{user epoch}:{type epoch}`. The hash
covers the type's config and the viewer's site roles. The epochs are two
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
| `group_type` | `machine_name` (key), `label`, `config` (the settings above, as JSON), `created`, `changed` |
| `group_relationship` | `id`, `group_id` (the group item), `kind` (`member` or `content`), `target_type` (`user` or `item`), `target_id`, `owner_id`, `state` (`active`, `pending`, `invited`), `created`, `data` (JSON); unique on group, kind, target type and target |
| `group_membership_role` | `relationship_id`, `role`: the individual roles of one membership |
| `group_stats` | `group_id` (key), `member_count` (active members), `content_count`, `last_activity`; every change moves the counts by what it added or removed, so a write costs the same in a group of any size |

A group is created with its counts and its creator's membership in the
item's own transaction. Changing a group type and adding content to its
groups are serialized on the stored type, so a content type cannot be dropped
while an item of it is being added.

Deleting a group item deletes its relationships, roles and counts. Deleting
an item or a user removes it from every group and corrects the counts, in
the same transaction. Deleting a group type removes its groups' memberships,
content and counts, so their items fall back to site access; the group items
stay, as items of their item type.

## Known limits

- A stage copy of a grouped item (an item on a non Live stage, with its own
  id) is not in the group: group rules see the Live item.
- `tap_item_access` is not asked about a governed grouped item: the group
  decides it.
- The plugin item host call `query-items` drops a grouped item the viewer may
  not see through `check_access`, after its query, so its pages can come up
  short until B298c.
- A deleted user's cached grants are not retired; nobody can sign in as
  them, and the entries expire within the hour.
