# The sitemap

`/sitemap.xml` is a [sitemap index](https://www.sitemaps.org/protocol.html#index),
not one document listing the whole site. It names the documents a crawler reads
next, and `robots.txt` still points at `/sitemap.xml` alone.

| Address | What it lists |
|---|---|
| `/sitemap.xml` | One `<sitemap>` per item chunk, and `/sitemap-pages.xml` when there is at least one listing page |
| `/sitemap-items-<n>.xml` | Published Live items, newest change first, `n` from 1 |
| `/sitemap-pages.xml` | Gather listing pages that have an address of their own |

The front page item, when `site_front_page` names one by its path or an alias, is
listed once, as the base URL with a trailing `/`, with its `changed` as `<lastmod>`,
and not under `/item/<id>` or its alias.

A plugin may not claim any of these paths, nor `/robots.txt` or `/llms.txt`.

## llms.txt

`/llms.txt` serves the text of the `llms_txt` site setting as
`text/plain; charset=utf-8`, beside `/robots.txt`. Write it in the admin at
`/admin/config/site` (main site) or load it with `trovato config import`,
which on a hosted install takes `--site <machine_name>` for a site's own text.
With no text set the answer is 404. A hosted site never serves the main site's text.

## Item chunks

A chunk lists at most 50,000 addresses, the protocol's limit, and each is read by
one query over `(changed DESC, id DESC)` that starts where the chunk starts and
stops at its limit, so a request costs one chunk however large the site. The
index's `<lastmod>` for a chunk is the newest `changed` among its items.

Where each chunk starts comes from a boundary list: one walk over the item
index that records the key of every 50,000th item. The list is kept in the
cache for an hour and rebuilt by the first request after that. Between
rebuilds a chunk number keeps its range of the list, so an item edited, added or
removed in the meantime moves to chunk 1 or leaves, and a crawler that reads
the chunks in order sees no item twice. An item that moves while a crawler
reads the chunks in another order can be listed twice, or once the next time.
When a new item makes chunk 1 one row too long, the chunk's oldest row is left
out and the list is rebuilt, at most once in ten minutes, so a busy site does
not walk its index for every page it publishes. A site with nothing to list
rebuilds its list every minute, so its first items appear soon. Chunk numbers are stable for an hour, not for ever, so a crawler
reads the index again. Only one rebuild runs at a time on a server. A chunk past the last answers 404.

A chunk can list fewer than 50,000 items: the rows a group hides, an item a
plugin denies and, when the anonymous role lacks `access content`, any item the
item check refuses are dropped from it, and it never borrows from the next. A
translated item is one entry per language, so a multilingual site's chunks hold
50,000 divided by the number of configured languages items, which keeps every
chunk within 50,000 addresses. The sitemap never names an address the
anonymous visitor would be refused.

## Leaving pages out

Both are set on the content type form, under Sitemap
(`/admin/structure/types/<type>/edit`), and stored in the type's settings.

- **List this type's pages in the sitemap.** On by default. Switched off, the
  type's items are not listed (`sitemap` is `false` in the type's settings).
- **Leave a page out of the sitemap when this field is checked.** A choice of
  the type's own checkbox fields, empty by default (`sitemap_exclude_field`).
  An item whose chosen field is checked is not listed; one whose field is
  unchecked or has no value is. The form refuses a field that is not one of the
  type's checkbox fields.

Leaving a page out of the sitemap does not tell crawlers not to index it; for
that the page needs a `noindex` meta tag.

## Listing pages

`/sitemap-pages.xml` lists each gather on this site whose `canonical_url` has
no `{argument}` segment, which the anonymous visitor may run and which a URL
alias on the site sends to the gather: a `canonical_url` alone does not serve
the page. A gather that
needs a permission the anonymous role lacks is not listed. Entries carry no
`<lastmod>`. Gathers with arguments, such as `/topics/{slug}`, are not listed.
