Feeds carry the full text by default (B664). A feed that does not name
`full_content` now sends each post in full, RSS `content:encoded` and Atom
`<content type="html">`, as well as its summary, so a feed reader shows the
whole post rather than about 300 characters. `full_content: false` still sends
the summary alone. The choice is now written on every save and export, true or
false, and the gather builder ticks the box unless the feed says `false`.

A feed's entries no longer depend on the columns its gather lists: a gather
over several types that lists only some columns, which sent each entry as a
title and a link, now carries each post's text too. Filters, order, size,
stage, item access and field access are unchanged. Links and images inside the
full text are absolute, and scripts, forms and their controls are left out of
it. A full text feed carries fewer entries rather than more than 8 MiB of
stored posts in one response.

Every feed reports itself changed once after the upgrade, so a reader polling
with an `ETag` or an `If-Modified-Since` from before it gets the new document
instead of a `304`.
