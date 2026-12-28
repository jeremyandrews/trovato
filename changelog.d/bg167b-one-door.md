Every translation is written by one function, and every reader puts it over its
original by one function. The translate screens, the host functions, the config
import, the demo generator and a clone each wrote the table with a statement of
their own, so a rule one of them had was missing from another. Nothing a site
stores or shows changes, with one exception, the config import.

**Breaking for a config set that holds such a file:** `trovato config import` is
refused what the translate screen is refused: a translation of a comment, one
into the item's own language, one without a title, and fields that are not given
by name. `--dry-run` names the file, and nothing of the set is written until it is
corrected or removed. A file that says exactly what is stored is not refused and
writes nothing, so a site's own export still goes back in. A file with a title
and no `fields` now stores an empty object; it stored a JSON null, which a
listing in that language could not merge with the original's fields.

A config import that changes a translation, or removes one, now fires
`tap_item_update`, as the screen does, and does not for a translation it leaves
as it was. When the plugins cannot be loaded to hear of it, the translations are
not written and the import says so.
