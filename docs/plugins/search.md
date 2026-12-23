# Search

The `trovato_search` plugin switches on the browser search index: a
[Pagefind](https://pagefind.app/) index the kernel builds from the site's
published items and serves as static files at `/static/pagefind/`. With it, the
`/search` page searches as the visitor types, in the browser, without a request
to the server for each query.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_search` / `trovato plugin disable trovato_search`.

The server search (what `/search` answers for an administrator or anyone who may
see more than an anonymous visitor, and `/api/v1/search`) is
part of the kernel and works whether this plugin is on or off.

## How the index is kept

- The first cron run after the plugin is on builds the whole index, so a new
  site has search with no manual step.
- After that, each cron run applies the changes made since the last one: an
  item saved, published, unpublished or deleted is usually updated at the
  next cron run. One run applies at most 10,000 changes; the rest wait for
  the runs after it, unless so many are waiting that a full rebuild is
  cheaper, in which case that run rebuilds the whole index instead.
- The index holds only what an anonymous visitor may see, because anyone can
  download it.

To rebuild it from scratch at the next cron run:

```bash
trovato search rebuild
```

## Configuring it

- **Configuration, Search** (`/admin/config/search`): ranking, type boosts,
  priority pages and the AI search settings. Each content type's field weights
  are on its own **Search** tab (`/admin/structure/types/<type>/search`).
- `PAGEFIND_OUTPUT_DIR`: where the index is written and served from
  (`./static/pagefind/` by default).
- In `host` tenancy mode the browser index is off, since one bundle would hold
  every site's items.

## Permissions

None of its own. Searching needs the kernel's `search content` and
`access content`, and the browser index is used only when the anonymous role
holds both.

## With nothing configured

It works with defaults: the first cron run builds the index from the published
items, and `/search` uses it for visitors. A site with no published items gets
an empty index.

## More

- [Part 9](../tutorial/part-09-ai-and-search.md#step-1-search) of the tutorial:
  the two search layers, who may search, field weights.
- [Search architecture](../design/search-architecture.md) and the
  [incremental index](../design/incremental-search-index.md).
