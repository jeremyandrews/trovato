Editors working in stages now always know where their edits go. Every admin
page carries, for anyone with `use stages`, a bar saying *Editing Live* or
*Editing in: Spring campaign* in words, a plain form to switch stage that
works without JavaScript (`POST /admin/stage/select`; the JSON
`/admin/stage/switch` stays), and for a publisher in a stage a link to its
review with how many changes it holds and how many need a decision. A front
end page viewed in a stage opens with *You are previewing Spring campaign.
Visitors see Live.* and a button back to Live, in every theme that keeps the
stock `base.html`; visitors and Live never see it.

The item edit form now says, without blocking anything, when Live was edited
after the stage's change (who and when), when another stage changes the same
item, and on Live when a stage changes it; a save in a stage says it is not
on Live until the stage is published. The content list has a Stage column, a
*Changed in stage* filter and a *Needs a decision* marker. Behind them is one
new call, `StageService::item_stage_status`, which reads where a page of
items is staged in one query and decides each conflict with the publish
plan's own `detect_conflicts`, so a notice and the publish screen never
disagree. A stage the viewer may not use is called "another stage". Each
admin page costs one more statement for a holder of `use stages` (the stage
list), and the content list one more for its whole page. A publisher working
in a stage also has that stage's review computed for the counts on every
admin page, a cost that grows with the size of the stage.
