# Semantic search

The `trovato_semantic` plugin finds items by meaning rather than by matching
words. It asks the site's embedding provider for an embedding of each item's
text (a list of numbers that places the text by meaning), stores it, and
answers gathers that rank items by how close they are to a phrase. A site wants
it for "similar items" lists or for a search where readers and writers use
different words.

**On by default:** no. The default applies only when a site first discovers the
plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_semantic` / `trovato plugin disable trovato_semantic`.

## Configuring it

It needs two things the plugin does not provide:

- **pgvector** in the site's database. Without it the plugin has nowhere to
  store an embedding.
- **An embedding provider**, chosen at **Extend, AI providers**
  (`/admin/system/ai-providers`).

**Configuration, Search settings, Semantic search**
(`/admin/config/search/semantic`) says whether the embedding table can be read
and, when it can, counts the items **Pending**, **Indexed** and **Failed**.
When the table cannot be read, the screen explains how to create it after
installing pgvector. **Queue items** queues up to 500 items that are not
embedded under the model now in use, starting where the last click stopped.
Use it after changing the embedding model, or after failures.

A gather uses it through the `semantic_similarity` filter. The rows it lists
still pass item access, so it never shows an item the viewer may not see.

Only content is embedded: pages and the other types a person writes, never media
items, comments, tags or form submissions.

What is sent: each item's title and the text of its fields, with markup
removed, up to 24,000 characters, from the queue in the background, never
while the save waits.

## Permissions

The plugin declares none. Its screen asks `administer site`, the permission of
the search settings screen.

## With nothing configured

Each save records the item as pending and queues a job. With no embedding
provider, or with the site's AI switched off, the job is dropped and the item
stays pending; nothing is logged as a failure. Cron also looks at 25 items a
tick for ones the plugin has never seen, and queues again an item pending for
more than an hour. Without pgvector nothing is queued, and a semantic filter
matches nothing. A provider that is enabled but refuses the request (no key)
fails the job, which is retried and then shown as failed.

With the plugin off, nothing about embeddings runs, and a gather with a
semantic filter fails: an administrator sees an error naming this plugin,
everyone else sees no rows.

## More

- [Part 9, Step 2](../tutorial/part-09-ai-and-search.md#step-2-ai-providers)
  sets up the AI providers.
