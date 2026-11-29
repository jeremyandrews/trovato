Five things a person could not do in a browser now work. Each one stopped a
step of the Ritrovo tutorial, where they were found.

An item under an editorial workflow could not be saved from its edit form
without moving it. The "Move to stage" select was marked required, and its
first option, "Stay on Live", has an empty value, so browsers refused the form
under the HTML rule for a required select's placeholder option ("Please select
an item in the list"), while the server would have taken the empty value as
"stay". The select is no longer required, and "Stay on …" is its placeholder,
so the form saves with the item left where it was.

The record reference field never found anything. The widget's default lookup
URL was a Tera `default(value=...)` literal, which was escaped and then escaped
again on output, so the browser read `&#x2F;api&#x2F;v1...` as a relative path
and every search went to `/item/{id}/&`. The template writes the default
directly now, so the speakers field on a conference finds speakers.

The translate screen blanked every field a translator left empty. It stored
each posted box, so an untouched Website URL was saved as `""` and the overlay
put that over the original, and the link vanished from the translated page. An
empty box is now a field not translated, and the reader sees the original.

Preview on a form with a Blocks field saved the item instead. The block editor
holds the submission until every editor has written its blocks, then submitted
again with `form.submit()`, which sends no button, so the server took every
Preview for a Save. It submits again with `requestSubmit()` and the button that
was pressed.

The admin edit form threw away the revision log message and recorded "Updated
via admin UI" for every edit. It records what the editor wrote, and the old text
only when they wrote nothing. Separately, the AI provider list's Test button
posted `multipart/form-data` to a route that reads a URL-encoded form, so every
test failed with a content-type error; it posts the form URL-encoded.
