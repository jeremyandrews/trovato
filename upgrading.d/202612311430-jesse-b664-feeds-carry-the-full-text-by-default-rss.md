## Feeds carry the full text by default

**Who this affects:** every site with an RSS or Atom feed whose owner wants
readers to see only the summary. That includes the `trovato_blog` plugin's feeds
(`/blog/feed.xml` and the feeds of each author and tag).

**What changed:** a feed that does not name `full_content` now carries each
post in full as well as its summary, so a feed reader shows the whole post.
Until now such a feed carried the summary alone. Trovato never recorded
whether a feed's owner had chosen the summary, so every feed saved without the
setting now carries the full text. A feed saved with `full_content: false`
keeps the summary alone. Each entry is also drawn from its whole post whatever
columns its gather lists, so a feed whose gather lists `id`, `title` and the
body's value now carries the summary and the text it lacked. Links and images
inside the text are absolute. A reader gets nothing the same visitor could not
see on the site: the same posts, and of each only the fields that visitor may
see.
A full text feed whose newest posts together hold more than 8 MiB carries
fewer entries, never a shortened one.

**What to do:** nothing, if the full text is what you want. To keep a feed to
the summary, open its gather at **Structure, Gathers** (`/admin/gather`),
untick **Each entry carries the full text** in the Feed section and save, or
set `"full_content": false` in the gather's `display.feed` (in a
`trovato config export` file, `full_content: false`) and import it. The choice
is now written on every save and export, true or false.

**Polling:** the upgrade marks every gather that has a feed as changed, so its
`ETag` and `Last-Modified` move once and every reader fetches the new
document.
