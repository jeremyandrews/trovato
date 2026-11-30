A gather row now carries its File fields' files, so a teaser list can show
an image with its alternative text using nothing but Gather and a template.
Each item row gets `files.<field>`, a list of `{id, url, filename, mime,
alt}`: the same shape the item page gives a template as `referenced_files`.
Before, a row held only the bare file id. Turning that id into a servable
address needed the file's stored URI, which no row carried, and a
hand-written relationship could not reach `file_managed` either, because a
join cannot key on a value inside an item's fields.

The files of the whole page are read in one query, however many rows and
files it holds. A file is given to a row only when that row's item references
it (or to an administrator). The row has already passed item access, so this
is a stricter form of the rule `/files/{path}` serves a file by, and a row is
never a way to reach a file the viewer could not fetch. A row with no such file has no
`files` key, and a gather that defines its own `files` keeps it.
