# Reviewing and publishing a stage

A stage holds changes that are not on Live yet: new items, edits of Live
items, URL aliases, menu links and deletions. Publishing a stage puts them on
Live in one step. This page is for the editor who does that. You need the
`publish stages` permission; administrators have it. Comparing an item also
asks what its revision pages ask: that you may view the item (on an internal
stage, a role grant such as `view any content`) and read its revisions
(`view revisions`, or edit access to it). Without them the comparison is not
shown; the rest of the screens are.

Nothing on these screens needs JavaScript, and every control can be reached
with the keyboard.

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
[the stage workflow design](design/stage-workflow.md), section 12.
