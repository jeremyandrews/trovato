# Reviewing and publishing a stage

A stage holds changes that are not on Live yet: new items, edits of Live
items, URL aliases, menu links and deletions. Publishing a stage puts them on
Live in one step. This page is for the editor who does that. You need the
`publish stages` permission; administrators have it. On an install of many
sites each site has its own stages: its owner has the permission there, and
nothing on these screens names or changes another site's. Comparing an item also
asks what its revision pages ask: that you may view the item (on an internal
stage, a role grant such as `view any content`) and read its revisions
(`view revisions`, or edit access to it). Without them the comparison is not
shown; the rest of the screens are.

Nothing on these screens needs JavaScript, and every control can be reached
with the keyboard.

## Making a stage

**Stages** under Configuration (`/admin/structure/stages`) lists Live and your
stages, and adds, edits and deletes them. It asks for `administer site`, or on
a hosted site's own address `administer site stages`, which the site's owner
has. A stage needs a label, and a machine name that config files know it by.
*Accessible* lets a visitor who knows an address read what is in the stage;
*Internal* does not. Mark one stage as the default and all new content is made
in it until it is published. A stage that still holds something is not deleted,
and the page says what it holds.

Live itself is every site's. On a hosted site its form offers one thing:
whether the site's new content lands there.

## Working in a stage

Anyone with the `use stages` permission sees, at the top of every admin page,
where their edits go: *Editing Live*, or *Editing in: Spring campaign*. The
words say it; the colour of the bar only repeats it. Beside them, *Work in*
lists Live and every stage, and *Switch* moves you to the one you choose and
brings you back to the page you were on. It is an ordinary form, so it works
without JavaScript. With `publish stages`, in a stage, the bar also links to
the stage's review: *Review and publish (12 changes, 2 need a decision)*.

![Editing in a stage](screenshots/B431/01-indicator-stage.png)

![Editing Live](screenshots/B431/02-indicator-live.png)

![Choosing a stage](screenshots/B431/03-switcher-open.png)

While you work in a stage, every page of the site you open says so at the
top: *You are previewing Spring campaign. Visitors see Live.* with *Switch to
Live*, and for a publisher *Review and publish*. Visitors who are not signed
in, and anyone working on Live, never see it.

![The preview banner](screenshots/B431/04-preview-banner.png)

### Notices on the edit form

The edit form tells you when the item you are editing is also changed
somewhere else. Nothing is blocked: you can always save, and the review page
decides what a publish keeps.

- In a stage, when Live was edited after your stage's change: *Live was edited
  after this change was staged (Anna, 1 December). Publishing will ask whether
  to keep Live's edit or this one.*
- In a stage, when another stage changes the same item: *Also changed in
  Autumn campaign.*
- On Live, when a stage changes the item: *Also changed in Spring campaign.
  Publishing that stage will ask whether to keep this edit.*

A stage is named only to someone who may use stages; anyone else reads
*another stage*. These notices come from the same rules as the review page's
conflicts, so the two never disagree.

![Live changed after staging](screenshots/B431/05-notice-live-modified.png)

![Also changed in another stage](screenshots/B431/06-notice-also-in-stage.png)

![Editing on Live an item a stage changes](screenshots/B431/07-notice-on-live.png)

After a save in a stage the message says where it went: *Saved in Spring
campaign. Not on Live until the stage is published.*

![After a save in a stage](screenshots/B431/08-saved-flash.png)

### The content list

*Content* (`/admin/content`) has a *Stage* column for anyone who may use
stages: *Live*, or the stage an item was created in, then each stage that
changes or deletes it, and *Needs a decision* when publishing will ask about
it. The filter *Changed in stage* lists only what one stage creates, changes
or deletes.

![The content list filtered by a stage](screenshots/B431/09-content-list-stage.png)

## The stages list

*Content, Stages* (`/admin/content/stages`) lists every stage except Live:
how many changes it holds, how many conflicts need a decision, and when it was
last published and by whom. *Review and publish* opens a stage. To create,
rename or delete a stage, use *Create, edit or delete stages*
(`/admin/structure/stages`).

![The stages list](screenshots/B430/01-stages-list.png)

## The review page

The page opens with one line: how many changes will go to Live, how many need
a decision, and how many are held back. Below it, from top to bottom:

**Needs a decision.** Each conflict, when there are any, always first. A
conflict is a change that something else also touched: Live was edited after
the change was staged, another stage changes the same thing, or the change
points at something that will not be on Live. Each one says what happened in a
sentence and offers two choices:

- *Skip: keep Live as it is.* Chosen for you. The change stays on this stage,
  and Live does not change.
- *Overwrite*, followed by what you would lose, such as the Live edit someone
  made after you staged yours.

Skipping a URL alias or menu link that was edited on Live also keeps the page
it leads to. If the same stage deletes that page, the deletion is held back,
even when you chose Overwrite for the page, because deleting it would take the
alias or menu link with it. The review names the alias or menu link the page
is kept for; choose Overwrite for both to delete them together. When a kept
menu link goes through one of the page's aliases, that alias stays too.

One choice covers everything in conflict about one change: an edit of a Live
item that Live and another stage both changed is one decision, and its
sentence says both.

*Compare with Live* shows the difference field by field; *View on Live* opens
the page as visitors see it now, and *View on the stage* as this stage shows
it, whichever stage you are working in.

![A conflict up close](screenshots/B430/03-conflict.png)

**Held back.** Each change that will stay on this stage when you publish, with
the reason in one sentence and a link to what it waits on: the decision that
skips it, or the page it points at.

**Will publish.** One section per kind of change (Items, URL aliases, Menu
links, Deletions). Each entry says whether it is New, Changed or Deleted, who
staged it and when (for items and deletions; a URL alias or menu link does not
record who staged it), and links to its compare and its discard. A deletion also
lists what goes from Live with it, such as the item's URL alias and menu link.

**Recent publishes.** The last ten publishes of this stage, each linking to
its result.

![The review page](screenshots/B430/02-review.png)

A stage with no changes says *Nothing to publish* and offers no button.

![A stage with nothing to publish](screenshots/B430/10-nothing-to-publish.png)

On a phone the page reads the same, one column:

![The review page at 390 pixels wide](screenshots/B430/09-review-390.png)

## Confirm

*Continue* takes your choices to a confirm page: *Publish Spring campaign to
Live?* It says the counts in sentences, lists every Overwrite you chose with
what it loses, and says how many conflicts are skipped and how many changes
are held back. When nothing is skipped or held back it offers *Delete this
stage after publishing*, checked.

*Publish to Live* publishes. *Back to review* returns to the review with your
choices still made.

![The confirm page](screenshots/B430/04-confirm-overwrite.png)

## Publish, and what happened

A publish writes exactly what you reviewed. If anyone changed the stage or
Live in between, nothing is written and you are back on the review, with your
choices kept and this notice: *This stage changed since you reviewed it. Check
it again before publishing.*

![The notice after a change since the review](screenshots/B430/07-stale-notice.png)

Otherwise you land on the result page: what was published, what was skipped
and what was held back, links to each changed Live item, and for each item
changed on Live a link to compare its Live version before the publish with
the one after. A deleted item has no such comparison: its revisions went with
it. Compare it before publishing.

![The result page](screenshots/B430/05-result.png)

*Compare Live before and after* puts what Live had before the publish first,
even when the staged version that replaced it is older:

![Live before and after a publish](screenshots/B430/11-result-compare.png)

## Undoing a publish

A publish can be undone in one step. The result page, and each publish in
the stage's list of recent publishes, has *Undo this publish*. It opens a
confirm page that says in sentences what goes back, for example *1 item
returns to its earlier version, 1 new item is removed, 1 deleted item and its
alias and its menu link come back.* Everything that publish touched returns
to how it was on Live before it: a changed item gets its earlier version back
as a new revision of the same item, a new item is removed, a deleted item
comes back with its revisions, its URL alias and its menu link, and a moved
alias moves back.

![The result page, with Undo this publish](screenshots/B432/01-result-with-undo.png)

Opening the confirm page changes nothing. It has one button, *Undo publish*,
which first checks Live. When nothing needs a decision, the undo is carried
out in that same step:

![The undo, confirm](screenshots/B432/02-undo-confirm-clean.png)

When Live changed since the publish, the button changes nothing yet and the
confirm page asks about each change the way the review page asks about a
conflict. That covers an item edited on Live, an alias or menu link edited in
place, and an alias or menu link added to an item the undo would remove.
*Skip*, the default, keeps what Live has now; *Overwrite* puts back what was
there before the publish and says what is lost. A later edit is never thrown
away unless you choose Overwrite for it. A page and the aliases and menu links
that lead to it stay together: an alias or menu link you skip keeps its page,
and a page you skip keeps all of them. A page the publish made goes only when
you choose Overwrite for everything asked about it:

![The undo asks about a page and its alias, edited on Live since](screenshots/b400f/01-undo-confirm-alias-edited.png)

![The undo, with a later Live edit to decide](screenshots/B432/03-undo-confirm-conflict.png)

An item the publish changed that was deleted from Live since cannot get its
earlier version back. The confirm page names it before the button, and the
rest of the undo goes ahead. A menu link that comes back returns under its
parent when the parent comes back too, and a deleted item comes back with the
references other items make to it.

The undo is a publish of its own: you land on its result page, which offers
*Undo this publish* in turn, and the original publish's page says it was
undone, with a link to the undo. A publish can be undone once; its page links
the undo instead. A publish is undone the same way after its stage was
deleted. If something on Live changed between the confirm page and the
button, nothing is changed and the confirm page comes back, saying so.

![The undo's own result page](screenshots/B432/04-undo-result.png)

An item, its alias and its menu link on Live before the publish, after it,
and after the undo:

![Before the publish](screenshots/B432/05-live-before.png)
![After the publish](screenshots/B432/06-live-after.png)
![After the undo](screenshots/B432/07-live-after-undo.png)

From the command line, `trovato stage undo <publish-id> --review` prepares the
undo and prints it with its fingerprint, and `trovato stage undo <publish-id>
--fingerprint <hex>` carries it out. To lose a later Live edit, give
`--overwrite <entity>` for it to both: the fingerprint belongs to the review of
those exact choices, so review with `--review --overwrite <entity>` and undo
with the same `--overwrite`. The stage an undo is prepared on holds that undo
and nothing else: it cannot be published or discarded from on its own, and an
undo whose stage was changed after it was prepared is refused.

Publish records are kept forever; `trovato stage prune-publishes --older-than
<days>` deletes old ones, of every site or with `--site` of that one, which can
then no longer be undone. A revision the
retention policy removed does not come back with an undo, and erasing an
account removes what the records kept of that account's content.

## Compare

*Compare with Live* shows one change field by field: Live's version against
the staged one, removed text struck through and added text underlined. A new
item says *Not on Live yet* and shows its staged fields; a deletion shows the
Live fields that will go.

![Compare with Live](screenshots/B430/06-compare.png)

## Discard

*Discard* removes one change from the stage. A confirm page says what goes
with it (a new item's staged URL alias and menu link, for example), and that
Live is not changed. After you confirm, the review says *Removed from Spring
campaign. Live was not changed.* If the change was edited, or something was
added to what goes with it, after the confirm page was shown, nothing is
removed: the confirm page comes back, saying so, with what goes with it now.

![Discard, confirm](screenshots/B430/08-discard-confirm.png)

## For developers

The screens and the service behind them are described in
[the stage workflow design](design/stage-workflow.md), section 12; undoing a
publish in section 14.
