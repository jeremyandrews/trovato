# Moderation workflows: configurable states and transitions

Status: decided (B301). Builds on content moderation (B158).

A moderated content type's items moved between exactly three states, Draft,
Published and Archived, by exactly five transitions, all three compiled into
the kernel (`content/moderation.rs`'s old `STATES` and `TRANSITIONS` tables)
and enforced by a database check constraint on
`item_revision.moderation_state`. A site that wanted a review step before
publication, or a legal sign-off stage, could not add one without forking the
kernel. This note decides where a workflow lives, what a state and a
transition are, how a type is assigned one, what a save that names no state
does, and what `config import` refuses.

## 1. Where a workflow lives

**Decision.** One site configuration variable, `moderation.workflows`, holds
every workflow a site has defined:

```yaml
key: moderation.workflows
value:
  workflows:
    - id: review
      label: Review
      default_state: draft
      states:
        - {id: draft, label: Draft, published: false, default_revision: false}
        - {id: in_review, label: In review, published: false, default_revision: false}
        - {id: approved, label: Approved, published: false, default_revision: false}
        - {id: published, label: Published, published: true, default_revision: true}
        - {id: archived, label: Archived, published: false, default_revision: true}
      transitions:
        - {id: create_draft, label: Create Draft, from: [draft], to: draft}
        - {id: submit, label: Submit, from: [draft, published], to: in_review}
        - {id: approve, label: Approve, from: [in_review], to: approved}
        - {id: publish, label: Publish, from: [approved], to: published}
        - {id: archive, label: Archive, from: [published], to: archived}
```

A save is always gated as a transition, so a new item (which starts at
`default_state`) and an author's repeated saves of a draft need a self move at
that state, `create_draft` here. `submit` also leaves `published`, which is
how a published item gets a forward review.

The kernel parses it into a typed `ModerationWorkflow` (`content/moderation.rs`,
beside the free functions it replaces): an id, a label, a `default_state`, an
ordered list of `State` and a list of `Transition`. It is loaded through
`ItemService`, read from Postgres on each use and not cached, exactly as the
stage workflow is (`docs/design/stage-workflow.md`): a change to the variable
is seen at once by every server, with no hook in the config storage,
including a `config import` from another process. This is a second,
independent variable from `workflow.editorial` (the stage workflow); see
[section 6](#6-how-this-differs-from-the-stage-workflow) for why the two are
not the same thing.

A content type names which workflow its items use in its own settings:

```yaml
type: article
settings:
  moderation: true
  moderation_workflow: review
```

`moderation` (a boolean) is unchanged from B158: it is what turns moderation
on for a type at all, and is still what `ItemService::is_moderated` reads, so
a previous release rolled back onto this data still reads every moderated
type as moderated. `moderation_workflow` is new, and names a workflow by id;
absent, it is `editorial`, the shipped workflow's id. A type names no workflow
means `editorial`, not "no workflow": `moderation: true` alone is still
`editorial`, the Draft/Published/Archived graph B158 shipped.

`ItemService::moderation_workflow(item_type)` is the one place that resolves
both: `None` when the type is not moderated; otherwise the workflow its
settings name, read from `moderation.workflows`. What a type does whose
workflow does not exist at run time, is not valid
([section 8](#8-workflow-rules)) or cannot be read depends on who asks:

- **A page** shows the `editorial` states and logs a warning naming every
  problem (`content::moderation::resolve`), so the content stays readable and
  its forms still open.
- **A write** is refused with the problems (`ItemService::load_workflow`,
  `WriteDenied::Workflow`) until the stored workflow is corrected. The
  permissions of `editorial` were not granted for this type's items, so they
  decide nothing about them.

## 2. States and transitions

A `State` is an id (at most 32 characters, matching `^[a-z][a-z0-9_]*$`), a
label, and two flags:

- **`published`**: whether an item in this state is shown to a holder of
  `access content`. Exactly what `status = 1` meant before; `status` is now
  derived from the state (`ModerationWorkflow::status_of`), not named
  directly by a save.
- **`default_revision`**: whether a save that reaches this state replaces the
  item row (the one visitors see, what `item.current_revision_id` points
  at), or, when the item is currently published, becomes a **forward
  revision** instead: recorded as a new `item_revision`, left beside the
  published one, with the item row and everything that reads it (the alias,
  the search index, `tap_item_update`) untouched. This is exactly what Draft
  meant in the shipped workflow (a save into Draft over a Published item
  never touched the item row) generalized to any non-default-revision state:
  `in_review` and `approved` in the example above are forward-revision states
  too, so an editor's work in progress on a live item never goes live by
  itself.

  A forward revision is possible only when the *current* item is published:
  saving a brand-new item, or editing one that is itself at a
  non-default-revision state, is an ordinary save of the current revision.
  Archived, in the shipped workflow, is `published: false, default_revision:
  true`: archiving an item unpublishes it and still replaces the item row,
  because there is nothing left published to protect.

  A published state must also be a default-revision one:
  `content::moderation::problems` refuses a state that claims to be visible
  to visitors and also not what the item row holds, since those two claims
  contradict each other.

A `Transition` is an id (its permission's second-to-last word), a label, the
states it leaves from (a list, since more than one state can reach the same
target the same way: Draft and Published both reach Draft in the shipped
workflow, Create New Draft), and the one state it arrives at. There is no
"stay" transition implied by anything: a save that asks to remain on the
state it is already on still needs a transition whose `from` and `to` are
both that state, exactly as `docs/design/stage-workflow.md` decided for stage
moves. The shipped `editorial` workflow's `create_new_draft` (`from: [draft,
published], to: draft`) and `publish` (`from: [draft, published], to:
published`) are what let an author keep saving a draft, or an editor keep
publishing, without a bespoke "stay" rule.

## 3. Permissions: derived, like a text format's

**Decision.** A transition's permission is `use <workflow id> transition
<transition id>`, derived from the stored workflows rather than listed in
`KERNEL_PERMISSIONS`, the same pattern a stored text format's `use <format>`
permission already follows (`routes::admin_user::grid_permissions`,
`config_storage::yaml::known_permissions`). The shipped `editorial` workflow's
five transition ids (`create_new_draft`, `publish`, `archive`,
`archived_draft`, `archived_published`) keep their ids, so `use editorial
transition publish` and the rest are unchanged for an existing site; only
where they live changed, from a compiled-in list to
a value every transition of every stored workflow derives.

`view latest version` (read access to a draft ahead of the published
revision, and the moderated content list) stays in `KERNEL_PERMISSIONS`: every
workflow needs it, whatever states and transitions it defines, so it is not
workflow-specific the way a transition permission is.

The permission grid (`/admin/people/permissions`) lists a derived permission
under the provider "Moderation workflows", with a description naming the
workflow and the transition by their labels. `config import`'s role
validation (`validate_role_permissions`) accepts a derived permission the
same way it accepts a plugin's declared one or a stored text format's; a role
file and a new `moderation.workflows` variable may arrive in the same import,
so a site does not have to import the workflow first and the role naming its
permissions second.

## 4. The write path

`ItemService::create_moderated` and `update_moderated` resolve the type's
workflow once and ask it, rather than naming Draft, Published or Archived:

- **Create.** A new item starts at `default_state`. An explicit
  `moderation_state` (or `status: 1`, mapped as below) names the transition's
  target from `default_state`; `moderation::apply_create` decides it.
- **Update.** The state of the item's latest revision (a draft ahead of the
  published one, if there is one) is `from`. An explicit `moderation_state`
  names `to` directly. A bare `status` change (what a plain publish/unpublish
  toggle, or scheduled publishing's save, sends) maps to a target by the
  current state and the status asked for:
  - `status: 1` maps to the first published state, in workflow order, that
    has a transition from `from`; if none is reachable, to the first
    published state regardless, so the refusal names the pair actually
    asked for (`from` to that state) rather than silently approving a
    same-state transition the workflow happens to have for an unrelated
    reason (a "create" self-transition, say).
  - `status: 0` from a published state maps to the first non-published,
    default-revision state (an "archive"-shaped one) reachable the same way,
    or to `default_state` if none is. When that is a draft, the save is a
    forward revision and the item stays published: a workflow whose published
    state cannot be archived has no way to unpublish. When `default_state` is
    itself published, the save is refused.
  - `status: 0` from anywhere else maps to `default_state`.
  - The `status` the item already has, from a state of that status, asks to
    stay in that state: it needs a transition from the state to itself, and
    makes no other.
  - No `status` or `moderation_state` at all, or `status: 1` over a draft that
    waits beside the published version, keeps the current state if the user may stay there, or moves to the
    first state they may reach if not. That move is made only when it leaves
    the item as published as it was and the same save sent again would go no
    further; otherwise the save is refused and must name a state. `editorial`
    is the exception, see [section 8](#8-workflow-rules).

  Whatever the target, `moderation::apply_save` decides it: the workflow must
  have a transition from `from` to it, and the user must hold its permission.
  The kernel's background principal, the `system` account, holds what its role
  grants like any other. The decision is made on the item as it was read and
  checked again once its row is locked: if another save has moved it since, the
  whole save is decided afresh on what that one left. A forward revision over a stage move is refused outright
  (`WriteDenied::ForwardWithMove`): the stage move has no item row to land on
  until the draft is published, where before it was silently accepted and
  dropped.

Scheduled publishing (`plugins/trovato_scheduled_publishing`) sends exactly
`{"id", "status": 1}` through `save-item`, with no `moderation_state`; it is
the bare `status: 1` case above, unchanged in shape, generalized in what it
resolves to. An item sitting in a state the workflow has no path to publish
from (nothing reaches a published state) is refused, the same as any other
save a workflow's graph does not allow.

`trovato import` and an `item` in `config import` ask the same model with the
`status` of the record. A command with no `--as` holds every transition's
permission, and still makes only transitions the workflow has; with `--as` it
holds the person's. A record fails when the workflow refuses it, when the
workflow would only record it as a draft beside the published item, and while
a draft of the item waits: writing the row would put that draft behind it.
Every column a record writes counts as a change, not only the title, the
fields and the status.

An item the site does not have yet moves from nowhere, so it is placed in one
step (`moderation::apply_placement`): in `default_state` when its status is
the record's, else in the first state that has it. The person must hold the
transitions of some way there from `default_state`. An operator holds them
all, so a migration brings published content into any workflow. A record that
gives an item another type is first a move in the workflow the item leaves,
then a placement in the new type's.

`config import` asks this of every item before it writes anything, and so does
its dry run; each save asks again on the row it has locked. The version the
import writes records the state the item got.

**Translations.** The words of an item in another language are in the workflow of
the item's type, each language by itself, from the state of its own latest version.
`content::translation_drafts::decide` asks the functions above and holds no rule of
its own; see [Translations as items](translations-as-items.md#who-may-do-what).

## 5. `config import`

A `moderation.workflows` value is checked twice, as the stage workflow's
value is:

- **`content::moderation::problems`**, the value's own rules, most of them
  one workflow's (`validate_workflow`): a state no chain of transitions leads
  to from `default_state`; a transition
  naming a state the workflow does not have; a transition with no `from`
  state at all (unreachable from anywhere, so never anything but dead
  configuration); two states, two transitions or two workflows sharing an id;
  a workflow with no published state; a `default_state` that is not one of
  its states; a workflow, transition or state id longer than 32 characters or not matching
  `^[a-z][a-z0-9_]*$`; a published state that is not also a default-revision
  state; the same state id meaning something different (a different
  `published` or `default_revision`) in two workflows of the same value,
  since the moderated list and the dashboard resolve a row's label by id
  alone, with no workflow attached.
- **`config_storage::yaml::validate_moderation_workflows`**, what needs the
  database and the rest of the import set: a content type, stored or
  arriving in the same import, naming a workflow that is in neither the
  incoming value nor already stored; and a workflow change that drops a state
  some stored `item_revision` of a type using that workflow, or of a
  translation of one of its items, still holds: one
  count query per removed state, scoped to the types using it, since nothing
  in this feature rewrites a stored revision (`UPGRADING.md`).

Either failure fails the whole import; nothing is written, as for every other
`config import` rule. An import that assigns a type to a workflow already
stored checks that one too, and so does the content type form
(`/admin/structure/types/{type}/edit`), which shows the problems and saves
nothing.

## 6. How this differs from the stage workflow

A moderation workflow and the stage workflow (`docs/design/stage-workflow.md`)
look similar (both are a configuration variable, resolved on read, validated
at import, each move gated by a permission) and are deliberately kept
separate:

- **What moves.** The stage workflow moves `item.stage_id`, which internal
  stage an item is on; a moderation workflow moves
  `item_revision.moderation_state`, whether a revision is published, a draft
  ahead of it, or something in between. An item has exactly one stage at a
  time and independently one moderation state; the two combine (an item can
  be on an internal stage and also Published, visible to anyone who may read
  that stage) rather than one implying the other.
- **States are strings, not rows.** A stage is a `category_tag` row with its
  own id; a moderation state is a string inside the workflow value itself,
  with no row of its own. A moderation workflow does not need one: unlike
  stages, nothing else in the kernel references a moderation state by foreign
  key, and a state's only properties (published, default-revision) live with
  it in the same value a transition does.
- **One stage workflow, many moderation workflows.** `workflow.editorial`
  names the one graph every stage move checks, site-wide. `moderation.workflows`
  holds every moderation workflow the site has, and a content type picks one
  by id; two types can use different ones.
- **No "no workflow" state.** With no `workflow.editorial` configured, only an
  administrator moves a stage. A moderated type always has a workflow: the
  type's own `moderation_workflow` setting, or `editorial` if it names none,
  which exists because the migration seeds it.

## 7. Contract

- The `moderation.workflows` variable, `ModerationWorkflow` and its derived
  permissions, the content type form's workflow select, and
  `WriteDenied::ForwardWithMove`: additive.
- Dropping `item_revision_moderation_state_check`: a contract change, carrying
  the marker naming the release whose code stopped relying on the database
  refusing a value outside `draft`/`published`/`archived`: every write path
  only ever stores one of the resolved workflow's own states, so nothing
  already written needed to change, and nothing after this release relies on
  the constraint to catch a bug.
- Permission names: unchanged for a site that keeps `editorial`.

## 8. Workflow rules

What holds for every workflow the kernel uses and every save of a moderated
item (B403):

1. **A workflow is valid or it is not used.** Its states, its transitions and
   the workflow itself have machine names, none twice, so every transition has
   a permission of its own. At least one state is published, and a published
   state is always what the item row holds. Every state can be reached from the
   one new items start in.
2. **A state changes only through a transition the user holds.** That is as
   true of an administrator (who holds every permission but gets no transition
   the workflow lacks), of the scheduler, which acts as the `system` account,
   and of an import.
3. **What visitors see changes only on a transition into a published or an
   archived state.** A draft saved over a published item is recorded beside it
   and changes nothing they see.
4. **The same save twice is the same as once.** A save that names a state or
   a status does nothing more when it is repeated. One that names neither never publishes,
   unpublishes or walks the item on, a step for each repeat.
5. **The state a save leaves is the item's when it lands**, not when the form
   was opened.

What stands outside them:

- The shipped `editorial` workflow, whatever its labels, keeps the mapping it
  has always had for a save that names no state, so rule 4 is not promised
  there: a role that may restore an archived item to Published but not to
  Draft publishes it by saving it with `status: 0`, and unpublishing an item
  twice archives it and then makes it a draft.
- An item created by an import has no state to leave, and is placed where its
  status says, within the reach of whoever imports it
  ([section 4](#4-the-write-path)).
- A past `revision` record of an import carries no state and changes no page.
- Publishing a stage makes the stage's revisions current. Its own workflow and
  permission decide that (`docs/design/stage-workflow.md`).
- Maintenance rewrites a published item's text in place, with no transition:
  `trovato domain rewrite-links`, the erasure of an account, and scheduled
  publishing taking an applied date off the item. A link rewrite is recorded as
  a revision in the item's own state, which is then its latest: a draft that
  was ahead of the published version stays in the revision list and is no
  longer the one an edit continues.

The images form of the Appearance page writes a media item's alternative text
itself (`crates/kernel/src/theme/uploads.rs`), and asks the model like any other
save. It cannot start a draft, so it refuses when the workflow would make one
or one is waiting, and points to the media item. An image it uploads is a new,
unpublished item with no state recorded, which reads as the workflow's default
state. Demo content, `trovato generate` and the media items made for attached
files insert new rows the same way.

The model is `apply_save`, `apply_create`, `apply_record`, `apply_placement`
and `validate_workflow` in `crates/kernel/src/content/moderation.rs`: pure
functions that every write moving a moderated item calls, apart from those
named above. The properties are in the same file, in `mod props`,
over random workflows of 2 to 8 states, permission sets and sequences of saves,
with the shipped workflow compared in every case with the rules it had before
the model was written:

```sh
PROPTEST_CASES=10000 cargo test -p trovato-kernel --lib content::moderation
```

Rule 5 and the paths into the model need a database:
`content_moderation_test.rs`, `moderation_workflows_test.rs` and
`theme_uploads_test.rs`, in `crates/kernel/tests/`.
