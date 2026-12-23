# Books

The `trovato_book` plugin arranges items into books: ordered trees of pages,
each page with previous, up and next links in reading order. A site that
publishes a manual, a course or any long text in chapters wants it, because a
menu says what is under a page and a book says what comes next.

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_book` / `trovato plugin disable trovato_book`.

## Configuring it

Books are built on the plugin's own screens, under **Structure, Books**
(`/admin/structure/books`):

- **Create a book** by giving the id of an existing item, which becomes its
  root page.
- Open a book (`/admin/structure/books/<book>`) to see its pages in reading
  order, **place a page** (an item id, its parent page, blank for the top
  level, and a weight), or remove a page.

Reading order is depth first, and siblings are ordered by weight, then title.
The item edit form has no book fieldset; placing a page happens on these
screens.

## Permissions

- `administer books`: create books and place, reorder and remove their pages.

## With nothing configured

Nothing visible. An item that is in no book is shown as it would be without the
plugin. Once an item is in a book, its page shows the book's navigation.

## More

- [Book outlines](../book-outlines.md): moving an existing book into a site.
