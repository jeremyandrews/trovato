A gather over a lightweight record type returns only the fields the record
type declares. Before, a gather with an empty `fields` list returned every
column of the record's table or view, including columns the plugin never put
in its field map, through the gather page and `/api/v1/query/{id}/execute` to
anyone allowed to run the gather. The page was `row_to_json` of whatever the
query selected, and field access decided only the declared fields: it could
remove a declared field the viewer was denied, but a column outside the field
map was never decided, so it was always returned. Each record row is now
projected in SQL to the record type's declared columns (its id, title, created
and changed columns, its author and published columns when declared, and its
field map targets, with only the declared keys of a `fields` document) before
field access runs, so every surface that reads a record gather gets the same
declared shape. An empty `fields` list means every declared field the viewer
may see, as it means every field for an item gather. A gather whose `fields`
names something its record type does not declare is refused when it is saved
and when it is imported, naming the field and the record type; a stored gather
that already names one still runs, without that field, and the kernel logs one
warning naming it; one that named nothing else returns the record id alone.
A field the viewer is denied is also removed when the gather lists it under a
label longer than PostgreSQL's 63 byte identifier limit, which the database
cuts and the removal used to look for in full.
