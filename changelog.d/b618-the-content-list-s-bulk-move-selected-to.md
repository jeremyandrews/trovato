The content list's bulk form offers *Move selected to stage* and its *Target
stage* select only to a viewer who may move an item to at least one stage, and
the select lists only those stages. The form listed every stage to every
editor instead of asking the move rule the item edit form already used, so an
editor with no transition permission saw every stage's name and every row they
moved was then refused. The list now comes from
`ItemService::stages_movable_to`, the stages `may_move` allows from at least
one other stage, read from the stage view the page already loads, so the page
runs no extra statement. Each selected item's move is still decided when the
action runs, as before.
