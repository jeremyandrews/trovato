# Stage workflow: moving an item between stages

Status: decided (B69 Part 2). Closes BL-92 and BL-93.

An item's `stage_id` was set once, on create, to Live, and nothing moved it
afterwards: no route, no host function, no bulk action. `StageService::publish`
moved a whole stage and no route called it. The tutorial shipped a transition
graph (`variable.workflow.editorial.yml`) that nothing read, and the stage
marked default was stored and never consulted. Sites worked around it by
writing `item.stage_id` with raw SQL, which skips revisions, taps, the search
index and the cache. This note decides how an item moves, who may move it, and
where new content lands.

## 1. Where transitions live

**Decision.** One site configuration variable, `workflow.editorial`, in the
shape the tutorial file already has:

```yaml
key: workflow.editorial
value:
  transitions:
    - {from: incoming, to: curated, permission: "edit any content", label: "Promote to Curated"}
```

Stages are named by machine name; the permission is a permission name. The key
stays `workflow.editorial` because that is what the tutorial ships and what a
site that followed it already has stored; renaming it would silently disable
every such site's workflow.

On a hosted site it applies only between Live and the stages the site got from
the network's when it was upgraded, never to a stage the site made itself
([hosted tenancy](hosted-tenancy.md)).

The kernel parses it into a typed `Workflow` (`models/workflow.rs`, beside the
stage model): a list of `Transition { from, to, permission, label }`, each
stage resolved to its id. It is loaded through `ItemService` together with the
stages, read from Postgres each time and not cached, so a change to the
variable or to a stage is seen at once by every server, with no hook in the
config storage, including a `config import` from another process.

Validation, twice:

- **At `config import`**, a `workflow.editorial` variable whose value does not
  parse, names a stage that neither exists nor is in the import set, or names a
  permission that is not a kernel permission, a declared plugin permission or
  one already granted, fails the import with a message naming the transition.
  The permission rule is the one role imports use (`validate_role_permissions`),
  so the two cannot disagree.
- **At run time**, an entry that does not resolve (a stage deleted since, an
  empty permission) is dropped with a warning and is never usable. A value that
  does not parse at all is an empty workflow, and is logged.

## 2. Who may move an item: default deny

A user moves an item from stage S to stage T only if

1. `ItemService::check_access(item, "edit", user)` allows it, and
2. the workflow has a transition from S to T whose permission the user holds.

An administrator may move any item to any stage, workflow or not. With no
workflow configured (no variable, or one with no usable transitions), only an
administrator moves items. No transition is implied by another: `a -> b` and
`b -> c` do not allow `a -> c`, and `a -> b` does not allow `b -> a`.
A "move" to the stage the item is already on is not a move and needs nothing.

The rule is one function, `ItemService::may_move`, called by `create` and
`update` and by the code that lists the stages a user may choose (the form
selector), so what the form offers and what the service accepts cannot drift.

## 3. Stage and status are independent

A transition changes `stage_id` and nothing else; the published flag is
`status`, gated as before by `publish content`. "Publish" on Live therefore
means two separate things a site may want together: the item is on the Live
stage (visible to anonymous visitors at all) and its status is published
(visible to those with `access content`). The tutorial's labels ("Publish",
"Unpublish to Curated") describe stage moves and still read correctly: moving
to Live is what makes curated content public; the item keeps its status. The
tutorial chapter says so.

## 4. What moves with the item

An item's URL aliases and menu links on the source stage move to the target in
the same transaction as the item row, through `stage::move_dependents`,
whose SQL is narrowed by an optional item. (A whole-stage publish no longer
calls it: since B400e it moves the rows its plan names, section 9.) An item's dependents are the aliases whose `source` is
`/item/{id}` and the menu links whose `path` is `/item/{id}`, on the source
stage. A conflict (the target already has an alias with that path) fails the
move and rolls back the item, rather than overwriting the target's row.

## 5. Creation and the default stage (BL-93)

`Item::create` binds the stage with one expression inside the one `INSERT`:

```sql
COALESCE($11, default_stage_of(<site>), <live>)
```

`default_stage_of` is the one answer to where a site's new content lands: the stage the
site marked as its default, or Live (`docs/design/hosted-tenancy.md`, "What S9 built").

No extra round trip, and every create path reaches it (routes, `save-item`,
the admin form, config import). Config import keeps binding Live explicitly.
On a site whose default is Live (the migration seeds it) nothing changes.

Creating directly on a stage other than the default counts as a transition
from the default stage to that stage and is checked as one. Creating with no
stage is not a move and needs no transition: content lands where the site said
it lands.

An author whose new item lands on an internal stage can still open and edit
it with no plugin enabled: `check_access` refuses anonymous users on an
internal stage, skips the published fast path, and then falls back to the
role permissions, where `edit own content` / `view own content` (or the "any"
forms) decide as for any other stage. The tests show it with a user holding
only `create page content`, `edit own content` and `access content`.

## 6. The one write path, and its three callers

`UpdateItem` gains `stage_id: Option<Uuid>`. `ItemService::create` and
`update` check the rule in section 2 and refuse with the existing item-level
denial (`access denied`, a 403 on every route), before the presave tap. The
stage change then rides `Item::update`'s own transaction with the new revision,
so revisions, `tap_item_update`, `tap_item_update_index` (and the search
vector, which a trigger maintains), file references and cache invalidation
happen exactly as for any other edit.

Every way in is a thin caller of that:

- **The edit forms.** A stage selector on the admin edit form and on the front
  end edit form, listing only the stages this user may move this item to (plus
  its current stage), absent when there are none. The submitted value is a
  stage id; anything else is refused.
- **A bulk action.** "Move to stage", with the target as its parameter, on the
  content list. The bulk action registry B68's design note describes
  (`BulkActionRegistry`) has not merged; the content list's existing action
  dispatch (`routes/admin_content.rs`) is today's registry, so the action is
  added there, to move into the registry with the others when it lands. It
  requires `edit any content` to submit and decides each item at execution
  time through `ItemService::update`, like the other actions.
- **`save-item`.** The JSON a plugin passes may carry `"stage": "<machine
  name>"` on create and on update; it is resolved through the stage cache and
  decided by the same rule as the acting user. An unknown machine name is
  `ERR_PARAM_DESERIALIZE`; a refused move is `ERR_ITEM_ACCESS_DENIED`. A
  background write with the `item_background` capability carries kernel
  authority, as for every other item decision.

## 7. Contract

- The workflow variable, the form selector, the bulk action and
  `UpdateItem::stage_id`: additive.
- `save-item` honouring a `stage` field it used to ignore: an existing host
  function's observable behaviour changes, so it is **frozen** by the version
  map, as BL-92's row says. The WIT signature and the SDK types do not change
  (the item JSON is untyped at the boundary), so `KERNEL_API_VERSION` does not
  move outside a release: it follows the next minor, and the change ships in
  that minor's notes. A plugin that never sends `stage` sees no difference
  except that its new items land on the default stage, which on an untouched
  site is Live.
- New content landing on the default stage: a behaviour change for a site that
  marked a stage other than Live default, recorded in `UPGRADING.md`.

## 8. Reading a stage (B69 Part 3)

Moving items is half of a workflow; the other half is an editor seeing the
stage they work in. Until B69 three places decided which stages a read drew
on, and none asked a permission: `/admin/stage/switch` stored any string as the
session's active stage (for an administrator), search and the alias fallback
read that value for whoever's session held it, and the gather routes took
`?stage=` from anyone, anonymous visitors included, whose `total` then counted
the published items on an internal stage.

**Decision.** One resolver, `routes::helpers::read_stages(state, viewer,
requested)`, answers every read: Live, or the requested stage with Live beneath
it for a holder of `use stages`. The request is `?stage=` where a route takes
one, else the session's active stage (`session_stage`). Without the permission
the request is ignored, not refused, so a shared link carrying `?stage=` shows
Live rather than an error. A stage that does not exist is Live. The permission
is asked on every read, so revoking it takes effect on the next request, not the
next login.

- `use stages` is in `KERNEL_PERMISSIONS`, granted to no role by any migration;
  an administrator holds it implicitly (`UserContext::can`).
- `POST /admin/stage/switch` keeps its CSRF check (first), then requires the
  permission (403), and answers 400 for a value that is not a stage id or names
  no stage. `null` or Live's id goes back to Live. `GET /admin/stage/current`
  requires the permission.
- Callers: search (HTML and JSON), the alias fallback (which loads the viewer
  only when the session names a stage, so a request with none costs nothing),
  and the gather routes (`/gather/{id}`, `/api/query/{id}/execute`, the ad hoc
  preview, and `execute_query_only`, whose callers, the feeds and route
  aliases, keep forcing Live).
- Item pages are unchanged: they load an item by id and ask `check_access`,
  which already denies an internal stage to anonymous visitors.

**Counting what the caller can see.** A gather's `total` was the SQL count,
which for anyone but an anonymous visitor included rows the post-fetch access
pass then dropped, and its pages started at raw offsets, so a page could repeat
or skip visible rows. Where SQL cannot decide the whole rule (a plugin votes
on item access, or one of the reads
[the query engine](Design-Query-Engine.md) lists, an anonymous read of an
Internal stage among them), an Item gather now reads the candidates' access
columns in rank order, in one query up to the existing scan cap (`max_scan`, 1000 by
default), decides each with the same `check_access`, and reports that count;
page N starts at the raw position of the visible row that opens it. The
backfill loop and its `access_capped` signal are unchanged. Past the cap the
count is of what was scanned, so it can under-report but never counts a row the
caller cannot see. Any other Item gather keeps its SQL count, which is exact
there. A record gather's published filter is an exact SQL predicate,
so it keeps its SQL count. Search keeps its SQL count because its predicate
is exact: `ItemService::search_visibility` leaves out the rows `check_access`
would deny (B248), a plugin denying an author their own draft aside, so the
count and the page share one `WHERE`.

**Pagefind is Live only.** The static index is built from published Live items
(`cron/pagefind.rs`) and served to everyone, so it never contains a stage's
content; an editor reading a stage uses the server-side search.

## 9. Publishing a stage (B400e)

Until B400e a stage publish detected some conflicts (config in two stages,
config changed on Live, an alias path in two stages), returned early on
Cancel, built the list of entities to skip and then never used it: every
write ran regardless, so Skip behaved as Overwrite. Items had no conflict
detection at all, and nothing checked what a publish left pointing at
nothing.

**Decision.** A publish is decided by one pure function and carried out by
code that only follows it.

- `stage/plan.rs`: `plan_publish(snapshot, resolution) -> PublishPlan`.
  `PublishSnapshot` is plain values: the stage's items (id, item group, when
  it was created), aliases, menu links and staged config, its deletion
  records, the Live rows the publish depends on or removes, and what the
  other stages hold of the same entities. `PublishPlan` is `Cancelled {
  conflicts }` or `Writes { conflicts, steps }`, each step a plain enum:
  `PublishConfig`, `PublishCategory` (both never planned: config and
  categories are not stageable yet), `MoveItem`, `DeleteItem`,
  `DeleteAlias`, `DeleteMenuLink`, `MoveAlias`, `MoveMenuLink` and
  `DiscardDeletion` (a deletion record of a kind the publish does not
  apply, dropped as it always was). The function is synchronous, total and
  free of I/O, every type is serializable, and it is a chain of small named
  functions, so a formal model can mirror it one function at a time.
- `stage/execute.rs`: loads the snapshot inside the publish transaction,
  locking what the steps write (`FOR UPDATE`) and every Live item a staged
  alias or menu link points at (`FOR KEY SHARE`, so it cannot be deleted
  under the publish), then runs the steps in order, consecutive steps of one
  kind as one statement. The search index queue is told what the steps move
  and delete, and the caches are invalidated after the commit, as before.
  `detect_conflicts` loads the snapshot the same way, without locks, and
  returns the plan's conflicts, so what an editor is shown is decided by the
  same rules as the publish. The publish loads its own snapshot afterwards:
  anything that changed in between (a Live edit, another stage's work) is in
  the conflicts the publish itself reports, and Cancel then writes nothing.

**Conflicts.** Reported for:

- a staged config entity another stage also stages, or whose Live revision
  is newer than the staged one (as before);
- a staged alias whose path and language another stage also has (as
  before), its entity id being the alias path;
- a staged item whose logical item (`item_group_id`) another stage also
  touches (`CrossStage`); and an item the stage deletes that another stage
  also touches (`CrossStage`) or that changed on Live after the deletion was
  recorded (`LiveModified`). Times are whole seconds, so a Live change in
  the same second as the deletion counts as after it: a needless report
  costs one Overwrite, a missed one loses the Live edit. Its entity id is
  the item's id. A stage's change to a Live item is a pending revision of it,
  with its own conflicts (section 11).
- a staged alias or menu link whose item will not be on Live after the
  publish (`MissingTarget`): an item on another stage, an item that does not
  exist, or a staged item that is skipped. It is never moved, whatever the
  resolution, and stays on its stage. So does a staged menu link whose
  parent will not be on Live, reported with the parent link as its target
  (`menu_link:{id}`): a child never reaches Live under a parent that is not
  there. The parent may be one that stays on the stage, one on another stage,
  or, in data from before B400f, part of a loop. A path is read as an item reference in each form
  the item route accepts and the kernel could have written: `/item/` and the
  UUID hyphenated or simple, all lower case or all upper case.

**Skip, Overwrite and Cancel now mean what they say.**

- **Skip** leaves the entity where it is: no step names it, and no step
  names what depends on it. A skipped item keeps its staged aliases and menu
  links on the stage; a skipped deletion keeps the item, what points at it,
  and the deletion record; a skipped alias path keeps every staged alias with
  that path, and the staged menu links to it, on the stage, even when the
  same publish deletes the item it points at. Skip applies to every conflict
  reported, the held references included.
- **Skip of a Live alias or menu link holds its item** (B400f). A stage may
  delete an item and, separately, an alias or menu link that leads to it. When
  the row was edited on Live since, it is a conflict of its own (section 14),
  and an editor may Skip it while the item's deletion goes ahead. Deleting the
  item removes every alias and menu link that leads to it, so the skipped row
  went with it, whatever the review page promised: `cascade_of_deletions` left
  out the staged rows a resolution skips and never looked at the Live ones.
  Keeping the row alone would leave it leading to nothing, so the item's
  deletion is held back instead, whatever its own resolution, and reported as
  `NeededBySkipped` with the rows it is kept for. The item is then planned as
  skipped: its pending revision, its staged aliases and menu links and the
  links under those stay on the stage, and everything that leads to it on Live
  stays there. "Leads to" is what the item's deletion would have removed: an
  alias to it, a menu link to it, or a menu link to one of its aliases. The rule reads the recorded deletion of the item, so it
  is the same whether that deletion was by revision or by time, and whether the
  item was itself overwritten, skipped or not in conflict.
- **A skipped deletion keeps the item whole** (B400f). An undo of a publish
  that made a page records the deletion of the page, of its alias and of its
  menu link, each on its own. Skipping the page used to leave the other two
  running, so the page stayed without its address. Now every alias and menu
  link an item's deletion would have taken stays while the item does, the ones
  the stage deletes in records of their own among them and whatever was chosen
  for those, and the review says which page each stays with
  (`depends_on_skipped`). A row whose item the stage only edits is not one of
  these: its deletion is a change of its own.
- **Which links lead through an alias** (B400f). One path can be the alias of
  two items, one per language. When one item is deleted and the alias of the
  other is skipped, or its item is, a menu link with that path stays with the
  one that stays. A link whose path is an item's own (`/item/{id}`) leads to
  that item only: an alias spelled like it is never resolved, and a staged link
  to an item never waits for one.
- **Overwrite** publishes the entity: the last publish wins. Since B429 a
  `PerEntity` resolution that does not name a conflicted entity skips it
  (section 10); before, it overwrote it.
- **Cancel** with any conflict writes nothing; with none it publishes.

**No dangling references.** Deleting an item in a publish removes what
points at it, exactly as deleting a Live item directly does
(`Item::delete_in`): its aliases on Live and on the stage, and the menu links
on Live and on the stage to its `/item/{id}` path or to one of those aliases.
The alternative, refusing the publish, was rejected because the direct delete
path already chose removal and a publish should not decide the same question
differently. A removed menu link hands its children, on any stage, to its
own parent, as `MenuLink::delete_in` does for every menu link delete; that
is part of what the `DeleteMenuLink` step means. A deletion record of an
item, alias or menu link whose id is not a UUID fails the publish and stays
recorded, rather than being dropped unapplied. References from other stages are left to those
stages: when one is published, its reference to the deleted item is held
back as a missing target.

**Menu parents, at every write** (B400f). A menu is a tree, and a link's parent
is on Live or on the link's own stage, so a Live link's parent is on Live.
The rule on stages is kept in the database, below every writer, by the deferred
constraint trigger `item_menu_link_stage` (migration
`20270102131531_incompatible_menu_links_into_items_checks`): what a transaction
commits is checked, not what it passes through. A commit that hangs a link takes
one advisory lock before it looks. That no link is its own ancestor is kept by the
kernel since links are items (BG15 part 20): every write of a link holds the lock
on the menu's record while it checks the tree and writes
(`content::menu_tree`), so two saves that are each allowed by what they read cannot
store a loop between them. SQL that writes `item` past the kernel can. That needs a commit to see what others committed, so
the trigger refuses a link hung in a repeatable read or serializable
transaction; the kernel writes menu links in none. What each writer does first is for the person:

- the menu form, the item form and the menu tools refuse the parent at its
  field (`menu_edit::check_link`, `item_form::save_menu_link`), and say the same
  of a save the trigger refused;
- a config import checks the tree the import leaves, following a chain out of
  the files through the stored links, names the file, and saves the links of a
  set in one transaction (`validate_menu_link_parents`, `save_menu_links`);
- a publish holds back a link whose parent will not be on Live;
- an undo puts a link back under its parent only when that is on Live or on the
  undo's stage, else under the nearest link above it that is, else at the top
  (`undo::nearest_parent`);
- an item moved to another stage takes its link along and leaves the links
  around it, so that link, and a link left behind under it, hang under their
  nearest ancestor where they may, else at the top (`MenuLink::rehang_in`).

Nothing stored is changed. A loop or a parent on another stage from before
stays as it is, its links can be edited, and a write that moves one of them has
to end where the rule allows.

**Order.** Steps run config, categories, items, dependents. Within items:
moves, then deletes. Within dependents: deletes, then alias moves, then menu
link moves (parents before children), then discarded records, so a moved
alias never collides with a Live alias the same publish deletes. Each step's reference is satisfied by
Live plus the steps before it.

**Guarantees, held by property tests** (`stage/plan.rs`, `proptest`
over random snapshots and resolutions; run at 10,000 cases each):

1. steps run in phase order and each step's reference is on Live or put
   there by an earlier step;
2. Cancel with any conflict yields no steps, and only Cancel cancels;
3. a skipped entity and its dependents appear in no step, a skipped Live
   alias or menu link included, whatever deletes it; what a skipped Live row
   leads to stays on Live, and an item deletion is held for that reason only
   when a skipped row needs it; an item that stays though the stage deletes it
   keeps every alias and menu link its deletion would have taken; and a staged
   menu link moves only under a parent on Live, and one that stays is skipped,
   depends on something skipped or is reported (B400f);
4. every entity touched by another stage or changed on Live after staging
   is reported (checked against an independent oracle);
5. every step names an entity of the stage: a staged row, a deletion it
   recorded, or a reference to an item the same plan deletes;
6. the published state has no dangling reference the publish made (an alias
   deletion recorded without its page's is an exception: a menu link through that
   alias stays, as when an alias is deleted by hand);
7. a snapshot survives a JSON round trip and plans the same.

**And proven** (B400f). `verification/` holds a Lean model of `plan_publish`,
function for function, and of what its steps write, and proves 1 to 6 for every
snapshot and resolution, not for the ones a test happens to draw. The theorems
are in `verification/Trovato/StagePublishTheorems.lean` (Cancel, Skip, the
conflicts, containment) and `verification/Trovato/StagePublishReferences.lean`
(reference order, nothing left dangling, the menu still a tree), and
`verification/Trovato/Main.lean` joins them with the access rule: a publish
shows a viewer nothing that the access decision does not grant on the stage an
item is then on. Where a proof starts from a database, it assumes what the code
above enforces: the snapshot `load_snapshot` reads under its locks, and the menu
rules, which the trigger `item_menu_link_stage` and the menu lock keep.
`stage_publish_lean_differential_test` holds the Rust to the model on generated
snapshots, 20,000 on every pull request and a million every night.
[verification/README.md](../../verification/README.md#publishing-a-stage-b400f)
lists the theorems. A change to `plan.rs` changes the model with it, or that
test fails.

**What did not change.** The counts (`items_published` is the items moved,
`items_deleted` the items deleted, `dependents_published` the aliases and
menu links moved; with nothing skipped, the same numbers as before), the
cache invalidation after commit, a staged alias that collides with a Live
alias of the same path still failing the publish on the unique constraint
rather than overwriting it, and config staging (still reported, never
written).

## 10. Review, then publish what was reviewed (B429)

Until B429 nothing reached `StageService::publish` but tests, nothing listed
what a stage would change, and nothing tied a publish to what anyone had
looked at: between reading the conflicts and publishing, the stage or Live
could change and the publish would carry the change through unseen.

**Review.** `StageService::review(stage, viewer, &resolution) -> StageReview`
loads the snapshot without locks, the way `detect_conflicts` does, in one
read only repeatable read transaction, so every row it shows is from the same
moment, asks `plan_publish` for the plan under the given
resolution, and describes it (`stage/review.rs`, all of it serde):

- changes grouped by kind: items (`new`, `changed` or `deleted`, with title,
  who staged it, when, and the Live revision a changed or deleted item
  replaces), URL aliases, menu links, and deletion records, each item
  deletion listing the Live aliases and menu links it takes with it (from the
  plan's dependent delete steps);
- conflicts, each with a stable `code` (`cross_stage`, `live_modified`,
  `missing_target`, `needed_by_skipped`), the `entity_key` an Overwrite names (`type:id`, as
  `ConflictResolution` reads it), a label, the other stage by name only when
  the viewer holds `use stages` (otherwise "another stage"), when Live
  changed and who changed it when its current revision records the author,
  and two sentences: what Skip keeps and what Overwrite loses ("Overwrite
  replaces the Live edit Anna made on 1 December.");
- held back: every entry that will not publish, and why (`skipped`,
  `missing_target`, `needed_by_skipped`, `depends_on_skipped`, or
  `cancelled`);
- counts, and a `fingerprint`.

Every entry carries a `key` (`item:{id}`, `url_alias:{id}`,
`menu_link:{id}`, `deletion:{type}:{id}`), the key discard takes.

**Fingerprint.** SHA-256, hex, of the canonical JSON (object keys sorted) of
four things: the snapshot with every collection sorted, the plan for the
resolution reviewed, the current revision id of every item the snapshot
names, and each staged menu link's title, menu, weight and hidden flag. The
snapshot is sorted before it is planned, so the same rows give the same plan
and the same fingerprint whether they were read locked or not. The revisions
are there because a staged item edited again keeps its `created`, which is
all the snapshot holds of it; the menu link fields because the snapshot holds
only a link's path and parent, and the rest reaches Live as it is when the
link moves.

**Publish what was reviewed.**
`StageService::publish_reviewed(stage, user, &resolution, fingerprint)` loads
the locked snapshot inside the publish transaction, plans it and recomputes
the fingerprint. A mismatch returns a `StaleReview` error carrying a fresh
review (built after the transaction rolls back, so no lock waits on it) and
writes nothing; otherwise the steps run exactly as every publish runs them
(`execute.rs`), and the outcome (`PublishOutcome`) holds the record id, the
fingerprint, the `PublishResult` (now serde) and each item changed. The
publish must ask for the plan the review was asked for: the fingerprint covers
the plan, not the words of the request, so a review without an Overwrite and
a publish with one that changes the plan do not match, while an `overwrite`
key that names no conflict changes nothing.

`publish_with_resolution` (and `publish`) run the same code without a
fingerprint to check. The loader holds a `FOR SHARE` lock on every Live item
the stage has a pending revision of until the commit, so a Live edit cannot land between the
plan and the commit: one in flight is waited for, then read, and for a
reviewed publish makes the fingerprint stale. A phase that fails rolls back
and says which phase failed; the database's own error stays in the server
log, since the result may go to a remote caller.

**Skip by default.** Wherever a resolution names some conflicts, an unnamed
conflict is Skip (`ConflictResolution::resolution_for`). The surfaces build
the resolution from an `overwrite` list (Overwrite for each key named, Skip
for every other conflict) or `cancel_on_conflict` (Cancel). So nothing on
Live is overwritten without someone naming it. `plan_publish` itself did not
change.

**Publish record.** Each publish that writes, through any entry point, adds
one `stage_publish` row in the same transaction: id, stage id and label, the user (none for the command
line), started and finished times, fingerprint, the resolution, the plan,
the counts (published, deleted, dependents, conflicts, skipped) and, per item
moved or deleted, Live's revision before and after. The row has no foreign
keys, so it outlives the stage and the user. `StageService::publishes(stage)`
lists them without their plan and items; `publish_record(id)` reads one
whole. `trovato stage publishes` takes a deleted stage's UUID. The audit row of a publish now also
records the dependents, conflicts and skipped counts and the record id.

**Discard.** `StageService::discard(stage, user, key)` removes one entry from
the stage and never touches Live: a staged item with the stage's aliases and
menu links pointing at it, a staged alias (by row id, or every staged alias
of a path), a staged menu link, or a deletion record (Live keeps the item,
which it never lost). It is audited. `discard_preview` returns the same set
without removing it, for a confirm step. Deleting a menu link hands its
children to its own parent, so a staged menu link with a child that is not on
the stage (on Live, or another stage) is refused rather than changing that
child.

**A site's host.** Each site has its own stages, and all of this works on them
there as on the main site. A stage of another site is "no stage", as an id that
names nothing is (`docs/design/hosted-tenancy.md`, "What S9 built").

**Has changes.** A stage has changes when it holds anything a publish would
carry: an item, config, a URL alias, a menu link or a deletion. The stage
lists ask for every stage in one query (`stages_with_changes`).

**Permission.** `publish stages` covers review, publish and discard. A
migration grants it to every role holding `administer site`. Listing stages
needs `use stages`.

**Surfaces**, each a permission check and one service call: the command line
(`trovato stage list | review | publish | discard | publishes`,
`docs/cli-reference.md`), the JSON API (`/api/v1/stages`,
`docs/api-reference.md`) and the MCP tools `list_stages`, `review_stage`,
`publish_stage` and `discard_from_stage`.

A transcript of the command line against a running kernel, with a seeded
stage holding one conflict of each kind and a deletion with a Live alias, is
in `stage-review-transcript/` (the seed and the script that produced it are
beside it).

## 11. An edit in a stage is a stage revision of the item (B441)

Until B441 a save while working in a stage changed the Live item at once, and
the only representation of a staged change to a Live item was a copy: a second
`item` row on the stage, with a new id and the original's `item_group_id`,
which a publish then moved to Live beside the original. Live ended up with two
rows for one page; the copy had its own id, so the alias, menu links, comments
and files of the original stayed with the original, and the page's address
showed the old content. The 2026-12 migrations converted those rows:
`20261224000100_set_aside_unconvertible_copies.sql` set aside the ones that
could not become revisions, and `20261224000102_retire_item_copies.sql` turned
every other one into a pending revision of its original (its translations kept
in `stage_retired_copy_translation`).

**Decision.** An edit in a stage is a revision of the same item that only the
stage sees.

- `item_revision.stage_id` (nullable) names the stage a revision was written
  in; Live revisions have none.
- `stage_item_revision (stage_id, item_id, revision_id, base_revision_id,
  staged_by, staged_at)`, one row per stage and item, points at the stage's
  pending revision. `base_revision_id` is the item's current revision when
  the stage first edited it (as the save read it, so a Live save landing
  between that read and the write is still a conflict); a second save in the
  stage moves `revision_id` and keeps the base and the first revision. The
  stage reference is `RESTRICT`: a stage holding a pending revision is not
  deleted.
- `stage_published_revision (revision_id, item_id, published_at,
  publish_order)` records each stage revision a publish made current. Live
  history (the revision list, preview and compare, revert, the moderation
  dashboard and "the latest revision" a moderated save starts from) is the
  revisions made on Live plus these, a published one ordered by when it was
  published; a stage's unpublished revisions are in no Live history. Times
  are in seconds, so within one second `publish_order`, a time ordered id
  taken at the publish, is compared with Live revision ids: a Live save made
  just before the publish in the same second stays older than it. "The
  latest revision" is two bounded index reads whatever the item's history:
  its newest revision made on Live (`item_revision_live_latest`, a partial
  index that holds no stage revision) and its newest published stage
  revision; the newer of the two wins.
- The `item` row, its denormalized columns, its search entry and every cache
  are Live's and are not written by a stage save. A stage save writes the
  revision and the pointer in one transaction (`Item::insert_stage_revision`)
  and fires `tap_item_update` with the stage's id. A pointer is written only
  for a revision of its own item made in its own stage
  (`Item::point_stage_at` refuses any other pair).
- A new item created in a stage is still an item row on the stage, and a
  publish moves it to Live as before.

**Writes.** `ItemService::update_moderated_in` (the item edit form, the
admin content edit form, the JSON API) asks `revision_stage(item, stage)`: an
edit of a Live item in a stage becomes a stage revision; an edit of the
stage's own item, of another stage's item, or a move, updates the row as
before (a publish makes a pending revision current on a Live item only, so
nothing else is given one). Naming the stage the item is already on is no
move, and is cleared before the save is placed. A revision holds title,
fields and status, so a stage save that would change the item's promotion,
sticky placement, author or authored on time is refused
(`WriteDenied::LiveOnlyInStage`) rather than saved without it. The routes
take the stage from `helpers::write_stage`, which never falls back to Live as
a read does: a session stage that cannot be read fails the save, and one that
no longer exists, or that the account may no longer use, refuses it (409)
with what to do. On a moderated type a stage
save starts from the stage's own pending revision (or the Live item as it
is), never from a draft on Live. Import
(`import/item.rs`) under a default stage other than Live writes a pending
revision of an existing item rather than overwriting it. Two things a stage
save of a Live item does not do: change or delete its Live menu link (the form
says so and leaves the link alone) or its comment settings, and its address
changes in the stage only (BG15x): the stage revision records it
(`item_revision.alias`), the stage gets a row of the item at the new address
and a deletion record of the item's Live row, which hides the old address in
the stage while it answers on Live. An emptied field is the deletion record
alone. Another stage's address is never touched, and no other item may take
the stage's address on Live or in another stage meanwhile (the address
claims in `item_unique`). The stage's row and its deletion record go with
the pending revision: a discard of either alone is refused, and a publish that
skips the revision keeps the Live address. A translation's address cannot be
changed in a stage; translations,
which have no versions yet, are refused in a stage for an item that is not the
stage's own (the translate and withdraw pages say so). That ends when a
translation is an item with stage revisions of its own
([translations-as-items.md](translations-as-items.md), parts T3 and T6).

**Reads.** Live item and gather reads are unchanged: no join, no condition,
no cache key gains the stage. (The Live history reads above leave a stage's
unpublished revisions out.) A read in a stage overlays the stage's pending revision on
the Live row: one indexed lookup on `stage_item_revision`'s primary key for an
item (`ItemService::load_in_stage`, `load_with_overlay`, the item page, the
edit form and the JSON item API), one query for a page of items
(`overlay_pending_page`, the admin content list), and for a gather one `LEFT
JOIN` of the stage's pointers and their revisions, added only when the gather
is read in a stage (`query_builder::add_pending_join`). The overlay replaces
the title and fields shown (a path into the fields, the whole `fields`
column, or `SELECT *`), as a translation does; filters and sorts read the
Live columns, so a gather in a stage finds the same rows as on Live and shows
the stage's version of each. The admin content list filters and searches the
same way: by Live's title and status, showing the stage's version of each row
it finds; whether a viewer may see a row, edit or delete it is decided on the
version it shows, as the item page decides it. No cache stores an overlaid item: the item cache
holds Live rows, the overlay is applied per request, and the edge cache serves
anonymous visitors, who cannot read a stage.

**Search in a stage shows Live results.** The search index has one entry per
item, Live's. A stage save does not reindex, so searching in a stage finds an
edited item by its Live text and never by its pending text. A stage aware
index is later work.

**Publish.** The snapshot carries the stage's pending revisions
(`PublishSnapshot.revisions`: item, revision, base, staged at, title) and, for
each of their items, Live's current revision (`LiveState.current`). Both are
`#[serde(default)]`, and the plan gains one step, added beside the others:

```rust
PublishStep::PublishRevision { item: Uuid, revision: Uuid }
```

in the items phase, after `MoveItem` and before `DeleteItem`. Conflicts for a
pending revision:

- `LiveModified` when Live's current revision is no longer the base. This is
  decided by revision ids, not timestamps: a Live edit in the same second
  counts, and a touch that writes no revision does not;
- `CrossStage` when another stage also has a pending revision or a deletion
  of the item;
- `MissingTarget` when the item is no longer on Live.

Publishes run one at a time (a transaction advisory lock taken before any
row lock): two publishes sharing a Live item, from two stages or one stage
published twice at once, would otherwise each hold a share lock on it while
waiting to write it. The executor (`execute.rs`) locks the Live items the
stage has revisions of (`FOR SHARE`) and then the pointers (`FOR UPDATE`):
the item before the pointer, the order an import, which locks the item it
changes, takes them in.
Then in one statement per batch it makes each revision current:
`current_revision_id`, title, status and fields from the revision, and
`changed` the publish time, on the same item row. It resyncs the items' file
references from the published fields (each type's field definitions read
once), records the revisions in `stage_published_revision`, deletes the
pointers, and queues the items for reindexing. An address the stage changed
is made current by the same publish: its deletion record removes the item's
Live row and the stage's row moves to Live; undoing the publish brings the old
row back. The menu links, comments, files and translations of the item stay
where they are, on the same id (from part T6 of
[translations-as-items.md](translations-as-items.md) a translation the stage
changed is an entry of its own and is published as one). The publish record lists the
item with Live's revision before (the old current) and after (the stage's).
Review lists each pending revision as a changed item, keyed `revision:{item
id}` for discard, with the Live revision it replaces and the author and time
of the revision the stage holds (one edit's, never the first edit's time
beside the latest edit's author); the fingerprint covers
the pointers through the snapshot. Discard of `revision:{item id}` deletes the
pointer and the revision, the stage's row of the address the revision gave
the item, and the stage's deletion record of the item's Live address.

**A stage's item rows are new items.** Every writer of an item row makes the
item its own logical item (`item_group_id` is its id), and the importers refuse
an id that already names another item's group (config import gave groups other
than ids before), so the planner moves a staged item as it is.

**Guarantees, held by property tests** (added to section 9's list):

8. after any plan no item id is on Live twice, and no logical item has a
   second Live row;
9. a pending revision publishes only onto its own item, on Live, not deleted
   by the same plan, and not skipped.

`item_group_id` stays: other stages' touches of an item are matched by it,
and every new item is written as its own group.

## 12. The review and publish screens (B430)

An editor with `publish stages` reviews and publishes a stage from the admin,
under `/admin/content/stages` (*Content, Stages*). None of the screens needs
JavaScript. Every decision is the service's; the handlers
(`routes/admin_stage_publish.rs`) only read and show.

- **Stages list** (`/admin/content/stages`): every stage but Live, with its
  changes, its conflicts in words and its last publish
  (`StageService::overview`). Creating, editing and deleting a stage stays at
  `/admin/structure/stages`.
- **Review** (`/admin/content/stages/{stage}`): one summary line, then *Needs
  a decision* (one fieldset per conflict, Skip checked by default), *Held
  back* (each entry with why and a link to what it waits on), *Will publish*
  (one section per group) and the recent publishes. `?overwrite=type:id`
  shows an Overwrite chosen, which is how *Back to review* keeps the choices.
- **Confirm** (`POST …/confirm`): `StageService::confirm` reads the stage
  once and, from that one read, checks that it is still what the review page
  showed (its fingerprint, under the resolution it was planned with, both
  kept in the review form's saved state) and plans the choices; a stale
  review goes back to the review with a warning. The page carries the new fingerprint and the Overwrites as hidden
  fields. Confirm writes nothing, so it is on the reviewed allowlist of
  `tools/surface_allowlist.rs`.
- **Publish** (`POST …/publish`): the `stage_publish` tool, which calls
  `publish_reviewed`. Stale: back to the
  review, choices kept, nothing written. Success: the result page. A failed
  phase: what failed, and that nothing was written.
- **Result** (`…/publishes/{id}`): from the publish record, which keeps the
  review's groups (`stage_publish.groups`, B430). Each item the publish
  changed on Live links to `…/publishes/{id}/compare/{item}`
  (`StageService::compare_published`): Live's revision before the publish,
  then the one after, in that order whatever their times, since an
  overwrite makes current a staged revision older than the Live edit it
  replaces. A deleted item has none: its revisions go with it.
- **Compare** (`…/compare/{key}`) and **Discard** (`…/discard/{key}`, a
  confirm page, then a POST through the `stage_discard` tool). The discard
  form keeps what its page showed goes (`EntryDiscard::removes`, a
  `DiscardPreview` naming the pending revision too) in its saved state and
  passes it as the tool's `expected`; `StageService::discard_expecting`
  compares it under the discard's row locks and removes nothing, a
  `DiscardChanged`, when the stage changed since.

**Groups, not kinds.** The screens read `StageReview::groups()`
(`stage/groups.rs`): one `GroupKind` per group, registered in order (Items,
URL aliases, Menu links, Deletions), each mapping the review's rows to
`ReviewEntry`s (key, label, change, who and when, outcome, a `CompareSpec`,
what a deletion takes with it, the conflict key an Overwrite names) and
discarding one of its entries. `decisions()` and `held()` present the
conflicts and what is held back by key: one decision per conflict key, since
a resolution is one choice per key, so a pending revision both Live and
another stage changed is one decision with both sentences. Each decision's radios are drawn
by the admin form macros in a partial (`admin/stage-review-entries.html`)
that the review form carries as one markup element, since their names come
from the conflicts' keys. Compare (`StageService::compare`) finds the
entry by key and reads what its `CompareSpec` names (an alias's Live side
is the Live alias of the same path, language and site,
`ReviewDetails::live_alias_sources`); discard (`discard_entry`, which the
`stage_discard` tool calls) and its preview ask `groups::owner_of`, one rule:
the first kind registered that claims the key. The kernel's four kinds are
registered first, so a key they claim is always the kernel's and is
discarded as before; the tool answers as it did. When menu
links become items with stage revisions and an alias part of its item's
revision, their registrations change and the screens do not;
`register_group_kind` is the seam a new kind, or a test's, is added through.

An item entry links to the item's page as Live shows it
(`groups::live_item_url`, `/item/{id}?stage=<Live's id>`) and as the stage
shows it (`groups::stage_item_url`). The item page reads `?stage=` through
`read_stages`, as it reads the session's stage, so the link shows the
version it names whatever stage the session reads, and Live to anyone
without `use stages`. A URL alias or menu link entry links to its path only:
how they are kept in a stage is a later change.

## 13. Editing in a stage: indicator, banner and notices (B431)

Where an editor works is said on every surface they edit from, and nothing
there decides anything: the review page of section 12 does.

- **Indicator.** `render_admin_template` adds `admin_stage`
  (`routes::stage_ui::admin_indicator`) for a holder of `use stages`: the
  session's stage in words, a select of every stage with Live first, and a
  plain form posting to `POST /admin/stage/select`, which checks the form's
  CSRF token and `use stages`, then stores the stage as the JSON
  `/admin/stage/switch` does (one shared function) and redirects to the page
  it was posted from, its query included (a path on the site, else
  `/admin`). Themed plugin admin pages carry it too. A publisher in a stage
  also gets the review link with `StageService::stage_counts`: the entries
  of the review's groups and the decisions its summary counts. One statement per
  admin page for the stage list; the counts only in a stage, where they cost
  a review of the stage on every admin page.
- **Banner.** `inject_site_context_for` adds `stage_preview`
  (`stage_ui::preview_banner`) for a signed in holder of `use stages` when
  the page shows a stage that exists: the stage an item link names
  (`?stage=`, passed as `stage_ui::PAGE_STAGE_KEY`), else the session's.
  `base.html` renders it right after
  `<body>`, outside every block, so a theme that overrides `page.html` or a
  block keeps it. On Live it costs nothing: no stage in the session, no
  statement.
  An item page's edit bar (B657, [themes.md](themes.md#the-edit-bar-b657))
  comes directly after it, so the stage warning stays first. The bar's Edit
  link opens the version of the session's stage, and its Translate and
  Revisions links open pages that read the Live item; each is offered only
  when the version its page reads allows it.
- **Status.** `StageService::item_stage_status(item_ids, viewer)` reads, in
  one statement, every pending revision (`stage_item_revision`), deletion
  record (`stage_deletion`) and new item of the logical items of a page of
  ids, with the Live item's current revision and its author. For each stage
  it builds the `PublishSnapshot` the publish would load for those rows and
  asks `plan::detect_conflicts`, so the notices, the content list marker and
  the review never disagree; `the_item_status_and_the_review_report_the_same_conflicts`
  holds them to it. Each entry is keyed by its review entry key
  (`revision:{id}`, `item:{id}`, `deletion:item:{id}`) and the kind of the
  group that claims it, so a later kind reports through the same call. A
  viewer without `use stages` reads "another stage".
- **Notices.** The admin and front end edit forms show
  `elements/stage-notices.html`: in a stage, Live changed after the stage's
  change (who and when) and the other stages that change the item; on Live,
  the stages that change it. A save placed in a stage adds "Saved in Spring
  campaign. Not on Live until the stage is published.", naming the stage
  the saved or created item is stored in, whatever the session works in.
- **Content list.** A Stage column and a *Changed in stage* filter
  (`changed_in`, the items a stage creates, revises or deletes) for a holder
  of `use stages`, with *Needs a decision* on a row with a conflict: one
  status statement for the page.

## 14. Undoing a publish (B432)

**The guarantee.** Anyone with `publish stages` can undo a completed publish
in one step. For everything that publish touched, Live returns to its state
before the publish; a Live edit made after the publish is never lost without
an explicit Overwrite; and the undo is itself a publish, recorded and
undoable. Nothing in it writes Live except `plan_publish` and its executor.

- **What a publish keeps.** `run_publish_undoing` asks every review group
  kind, inside the publish transaction and before the first write, what Live
  holds of each entry it publishes (`GroupKind::snapshot_before`), and keeps
  the answers in `stage_publish.undo` as `[{kind, key, before}]`
  (`stage::undo::UndoEntry`). Items keep the Live revision a pending revision
  replaced (revisions are kept, so no copy) and the revision a new item was
  published at, with the current version of each translation that went with it;
  URL aliases and menu links moved to Live keep their ids; a
  deletion keeps the whole row (`to_jsonb`), and for an item its revisions,
  its `stage_published_revision` rows, its translations (the rows of
  `item_translation`, and those that are items with every version, part T3 of
  [translations-as-items.md](translations-as-items.md)), the Live alias
  and menu link rows its delete took (not those the stage deleted itself,
  which are entries of their own), and the items whose references name it.
  A URL alias or menu link the publish made keeps the version of its row
  (`md5` of the row less its stage and times). A later group kind adds its own pair
  of functions; the record does not change. Records are kept until an
  operator runs `trovato stage prune-publishes --older-than <days>`, for
  every site or with `--site` for one.
- **The inverse is a stage.** `StageService::prepare_undo` (and
  `undo_review`, with a resolution) makes a generated stage, "Undo: <stage
  label>, <publish time>", once per publish (`stage_publish.undo_stage_id`),
  and each kind puts its entries' inverse on it (`GroupKind::restore`) in one
  transaction: a pending revision of the same item carrying the old
  revision's values, based on the revision the publish made current; a
  deletion record of each item, alias or menu link the publish created; and
  each deleted row inserted on the stage with its original id. A record
  naming a kind this build does not have, or an entry its kind kept nothing
  for, is refused with a sentence before anything is written. The review of
  that stage is the ordinary review: a Live save since the publish is a
  `live_modified` conflict, Skip by default. A link whose parent is restored
  after it is put under that parent once the parent is back, and one whose
  parent is on another stage hangs under the nearest link above that it may
  (section 9). The stage is
  built with a digest of what it holds (`stage_publish.undo_stage_digest`);
  until its undo, a direct publish of it and a discard from it are refused,
  and the undo is refused when the digest no longer matches.
- **Plan additions.** An undo deletes an item its publish created only
  while Live still has the revision the publish left current: a
  `Deletion::Item` may carry `base` (`stage_deletion.base_revision_id`), and
  `plan::item_live_modified` then decides by revision ids, as it does for a
  pending revision, instead of by time, so a Live edit in the same second as
  the publish is still a conflict. A based item deletion is also a conflict
  when its cascade would take a Live alias or menu link the stage does not
  delete itself, as it was. So is any item deletion that would take a
  translation added or changed since it was recorded
  (`HostedTranslation::since_deletion`): a based one lists the translations and
  their versions in `stage_deletion.base_version`. `Deletion::UrlAlias` and `Deletion::MenuLink`
  may carry `base` too (`stage_deletion.base_version`), with the current
  versions in `LiveState::rows`: a row whose version differs is a
  `live_modified` conflict of its own, and Skip keeps it, with the item it
  leads to when the stage deletes that item (section 9, B400f). Without a base a
  deletion is decided as before, and serializes as before. The properties
  `every_live_modified_item_has_a_cause`, `every_live_modified_row_has_a_cause`
  and `a_changed_row_goes_only_by_an_overwrite`, with the existing conflict
  property, cover them. No new step kind: a deleted row comes back by being on the
  stage with its id, and `MoveItem`, `MoveAlias` and `MoveMenuLink` publish
  it.
- **One step when clean.** `StageService::undo(publish_id, user,
  resolution, fingerprint)` publishes the generated stage through the same
  `run_publish` path as `publish_reviewed`, checking the fingerprint, and in
  the same transaction records `undoes` on the new record and `undone_by` on
  the original (a second undo finds it set and is refused). The generated
  stage is deleted when it published whole; with a conflict skipped it stays,
  holding what did not go.
- **Surfaces.** The result page and the stage's recent publishes offer
  *Undo this publish*, which opens
  `/admin/content/stages/{stage}/publishes/{id}/undo`: what goes back in
  sentences (`undo::UndoCounts::sentence`) and what cannot come back (an
  item the publish changed that Live deleted since, `undo_gaps`), and one
  button. Showing it changes nothing: the button prepares the undo and
  carries it out when its review asks nothing, and otherwise comes back to
  the page, which then asks each conflict as the review page asks it. The CLI is `trovato stage undo
  <publish-id> [--review] [--fingerprint <hex>] [--overwrite <entity>]...`,
  the JSON API `GET /api/v1/stage-publishes/{id}/undo-review` and `POST
  /api/v1/stage-publishes/{id}/undo`, adapters over the tools
  `undo_stage_publish_review` and `undo_stage_publish` (the second with
  `review: true` for MCP's review mode). The read tool, the `GET` and the
  write tool's description never prepare: before the undo is prepared they
  answer `prepared: false` with what goes back and no review.
- **Retention and erasure.** A revision the retention policy removed is
  not restored with its item. Erasing an account (`user_erasure`) scrubs
  the records: an item of that account a publish deleted no longer comes
  back (its entry keeps only that it is gone), and the account's other
  revisions kept there take the erasure's replacement author.
- **Limits.** Undoing one item of a publish is the per item compare and a
  manual revert. A menu link deleted by a publish comes back, but the
  children it handed to its own parent when it went stay where they were
  moved: putting them back would edit a Live menu link the publish did not
  stage. Comments deleted with an item do not come back, for the same
  reason. An item the publish changed that Live deleted since cannot get
  its earlier version back; the confirm page, the review tool and the CLI
  name it, and the rest of the undo goes ahead.

