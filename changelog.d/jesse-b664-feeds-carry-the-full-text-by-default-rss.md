Feeds carry the full text by default (B664). A feed that does not name
`full_content` now sends each post in full, RSS `content:encoded` and Atom
`<content type="html">`, as well as its summary, so a feed reader shows the
whole post rather than about 300 characters. `full_content: false` still sends
the summary alone. The setting was only written when it was on, so a feed
whose owner chose the summary could not be told from one nobody had touched,
and with the default flipped unticking the box would have saved nothing: it is
now written on every save and export, true or false, and the gather builder
ticks the box unless the feed says `false`.

A feed's entries no longer depend on the columns its gather lists. An entry was
drawn from the row the gather returned, which for a gather over several types
that lists `id`, `title`, `created` and the body's value carried no type, so
every entry was a title and a link. An item gather is now fetched for its feed
without its field list, as a page drawn through a lens already is, with its
filters, order, size, stage, item access and field access unchanged, so each
entry has its item's type, fields and text formats. Links and images inside
the full text are made absolute against the entry's link, and scripts, forms
and their controls are left out of it.

The upgrade's migration marks every gather with a feed changed, so a reader
polling with an `ETag` or an `If-Modified-Since` from before it gets the new
document instead of a `304` until the next post.
