Content moderation states and transitions are site configuration now, not
three compiled-in constants.

A moderated type's items moved between Draft, Published and Archived, full
stop: the states, the five transitions between them, and the permission each
one needed were `content::moderation`'s `STATES` and `TRANSITIONS` tables and
a database check constraint on `item_revision.moderation_state`, none of
which a site could change. Adding a review step before publication, or a
legal sign-off stage, meant forking the kernel.

States and transitions are now one site configuration variable,
`moderation.workflows`, parsed into a typed `ModerationWorkflow` a content
type names by id (`moderation_workflow` in its settings, defaulting to the
shipped `editorial` workflow, which is exactly the old three states and five
transitions under their old permission names). Each state says whether it is
published and whether a save into it over a published item replaces the item
row or waits beside it as a forward revision, which is what let Draft keep
its old meaning without hard-coding it. Each transition's permission is
derived the same way a stored text format's `use <format>` permission is:
one `use <workflow id> transition <transition id>` per transition of every
workflow a site has defined, listed on the permission grid and accepted by
`config import`'s role validation. `config import` also validates a workflow
value itself (a transition naming a state the workflow lacks, a workflow with no published state, a
state id that is not machine-name shaped, a type naming a workflow that does
not exist, a workflow change that would orphan a state some stored
revision still holds) before anything is written.

The write path, the item form's state selector, the moderated content list,
the dashboard's review panel and the revision history all resolve the type's
workflow instead of naming Draft, Published or Archived directly. A status-
only save (what scheduled publishing sends) maps to the first published
state reachable from the current one, or the published state itself if none
is reachable, so the refusal names the pair actually asked for rather than
silently keeping the item where it was. A stage move requested together with
a forward revision over a published item used to be accepted and silently
dropped; it is now refused, naming that the two must be saved apart.

The migration drops the check constraint (every write still only ever stores
one of the workflow's own states, so nothing already written needed to
change) and seeds `moderation.workflows` with exactly the old three-state,
five-transition workflow, so an existing site's roles, permissions and items
are unaffected.
