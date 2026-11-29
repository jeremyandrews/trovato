A breadcrumb now links every crumb but the current page, and its crumbs are
the pages above this one in its address rather than a content type's name.

The item route built `Home › {content type label} › {title}` and the gather
route `Home › {title}`, every crumb after Home with no path, which the kernel's
`page.html` printed as `href=""`, a link back to the page itself. The type
label was never a page at all, so no link it could carry would have been
right, and sites patched the trail by hand in their templates. Both routes now
call one helper, `routes::helpers::breadcrumb_trail`, which walks the parent
segments of the page's address and keeps each one that is a page the visitor
may open: an item alias, a gather page, or a plugin's page route, titled as
that page is. `/learn/part-1` under a gather page `/learn` is
`Home › Learn › Part 1`; a segment that is no page (`/blog/2026` in
`/blog/2026/post`) is left out, and so is any page the visitor may not open:
an unpublished item's alias for an anonymous visitor, a gather or plugin route
behind a permission they lack. An item parent is titled in the page's language
when it has a translation. An item that lives only on a non-Live stage is a
parent crumb in a stage preview only for an administrator, since deciding
anyone else's view of it would cost a query per parent. The address walked is
the one the page was asked at (an item reached at `/item/{uuid}` walks its
alias), and where an alias exists on several stages or in several languages
the parent named is the one that address serves. Every crumb keeps its `{path, title}` shape, with
the language prefix in the path, and the last one adds `current: true`;
`page.html` links every crumb that has a path, marks the last
`aria-current="page"`, and never writes an empty `href`. The front page has no
breadcrumb.

All the parents are resolved in one query, and only when the address has
parents: an item at `/item/{id}` or a gather page at `/news` costs nothing
more than before, and a deeper address one query. The generated site's tag
page (`/blog/tag/topic-1`) goes from 19 statements to 20 on a cold anonymous
visit, and its item page does one cache lookup fewer.
