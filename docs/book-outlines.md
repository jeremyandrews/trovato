# Book outlines: moving a book in

`trovato_book` gives a set of items an outline: a root, pages under it, and
previous, up and next links on every page. The outline is not in the items, so
moving a site's content does not move it. Import and export carry it.

## Moving a book in

Add one `book_page` record per page to the import file, after the items it
names:

```json
{"type":"book_page","item":"<page item id>","book":"<root item id>","parent":"<parent item id>","weight":0}
```

The root has `"book"` equal to its own `item` and no `parent`. Then:

```sh
trovato import --site <site> outline.ndjson
```

`trovato_book` must be enabled on that site (`trovato plugin enable`, or
`trovato site plugin`). A file with an outline it cannot place is refused on the
line of the record, and nothing is written. Running the same file again changes
nothing, and a changed `weight` or `parent` is an update.

## Moving a book between installs

```sh
trovato export books --site <site> --output outline.ndjson
trovato import --site <other-site> outline.ndjson
```

The file holds each page's item and its place, so it imports into a site with
the same authors and content types. The record format, what is checked and how
a delete works are in [design/import.md](design/import.md#book-outlines).
