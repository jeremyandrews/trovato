A moderation workflow is checked whenever it is loaded, and every write that
moves a moderated item asks one model.

The rules of configurable workflows were spread over the item service, the
importers and the config checks, and each kept its own version. A workflow with
a state nothing leads to was accepted. Content import and config import wrote an
item's status straight to its row, so a record could publish a draft past its
review, and could leave a stored state that said one thing beside a row that
said another. A draft that was decided just before an editor published landed on
top of the published version and took the page down. In a workflow of the site's
own, a save that named no state moved the item a step further each time it was
sent, as far as publishing it, and publishing an item that was already published
could archive it.

`apply_save` and `validate_workflow` in `content/moderation.rs` now hold the
rules, as pure functions with properties over random workflows and sequences of
saves. The form, the JSON API, scheduled publishing, `trovato import`,
`config import` and the alternative text of a theme's images all go through
them, and a save is decided again when another one has moved the item before it
lands. An import leaves an item alone while a draft of it waits, places a new
one only where its `--as` person could have moved it, and does not take a
change of type as a way out of a workflow. `config import` checks its items
before it writes any. An invalid workflow is refused by `config import` and by
the content type form with its problems listed; if it is already stored, saves
of its items are refused until it is corrected. The first edit of an item in a
stage leaves the item's own state. The shipped `editorial` workflow decides every
save as it always has. `UPGRADING.md` says who has to check something.
