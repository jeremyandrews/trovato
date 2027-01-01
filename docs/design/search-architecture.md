# Trovato search architecture

Search has two backends that serve different readers. PostgreSQL full text search answers server side callers: the `/search` page without JavaScript, the JSON API, the chat retrieval step and anything that has no browser. A static Pagefind index answers the browser, instantly and with no server load, and optional AI stages add query expansion, summaries and follow-up questions on top of it. Each stage works without the ones after it, so a site can run on Postgres alone, add the static index, or add AI.

The static index is built by the kernel, not by a plugin, because a WASM plugin has no filesystem. The kernel serves search AI from its own routes for the same reason it serves chat: it holds the provider keys.

## The two backends

### PostgreSQL full text search

`item.search_vector` is a `tsvector` that a trigger keeps current. The trigger `trg_item_search` fires before an insert, or before an update of `title`, `fields` or `type`, and calls the function `item_search_vector`. A comment is an item with a vector of its own, its search entry, which the trigger `trg_item_search_comment` writes with the comment, so it is searchable inside its own transaction. A comment write leaves its item's vector alone.

The vector holds:

- the title, at weight A;
- every text field the type declares (`Text` and `TextLong`, value and summary), plus a `Link` field's title and a `List` field's label, each at the weight the item's site gives it, and at D when it has none. A weight says how much a field counts. It does not decide whether the field is searched.

A comment's entry holds its subject, its body and the text of the fields its type adds, all at D, as far as every reader of the comment may see them: no field limited to roles, no link to an item, nothing of a comment that is not published or stands under one that is not. Hiding a comment empties the entries under it in the same transaction. Above 10,000 of them cron does it, and until it has, no search reads those entries.

Markup is stripped before indexing. A weight is a letter from A to D for one field of one content type. Every site has its own: `search_field_config` holds what plugins ship, `site_search_field_config` what a site set, and once a site has set one weight of a type only its own weights of that type count. The database function `search_weights_of(site, type)` answers which those are. An administrator, or on a site's own host its owner, sets weights on the type's search screen, and a config set carries them. A change is applied to the site's content of that type at the next cron run.

A type can switch itself out of search or switch its comments out. Both are stored in the type's settings under `search`, as `{"include": ..., "comments": ...}`, and only an explicit `false` turns one off. The screen is `/admin/structure/types/{type}/search` and needs `administer site`, or `administer site item types` on a site's own host. A comment type has no such screen. Saving it recomputes the type's vectors and queues the type's items for the static index. Comments need nothing: a search asks for the switches as they are, and for the item's comment mode, so a change holds at once.

`SearchService::search` builds the query. The visitor's words are read the way `websearch_to_tsquery` reads them: every word must match, a quoted phrase matches as a phrase, `or` matches either side and a leading dash excludes a word. An item is searched together with its comments, piece by piece: each word may stand in the item or in any of its visible comments, a phrase stands whole in one of them, and an excluded word removes the item when either has it. The kernel then renders each word as a prefix match, so `kernel` finds `kerneltrap`. Parsing never fails on punctuation. An item that holds every word itself comes before one found with the help of its comments. Then results are ranked by `ts_rank` of the item's own words times the type boost from the search settings, then by creation date, and each carries a `ts_headline` snippet of the item's own text with markup stripped.

What a visitor finds depends on who they are, in one predicate shared by the count and the page, so a total never counts a row the page does not show. Server search covers the Live stage and, for a holder of `use stages` who switched to a stage, that stage as well. It needs `search content` and `access content`. [../admin-permissions.md](../admin-permissions.md#search) lists who finds what, including unpublished items, group rules and plugin access answers.

### The static Pagefind index

[Pagefind](https://pagefind.app/) is a static search library: a prebuilt, chunked index in static files, and a script that loads only the pieces a query needs. Search runs in the browser. There is no request and no query on the server, a CDN can serve the files, and a very large site's index loads in pieces.

The index contains only what an anonymous visitor may see. The files are public, so the kernel builds them as the anonymous role through the same item and field access seam a page view uses. An unpublished item, an item on a stage other than Live, a field a plugin denies to anonymous visitors, and an unpublished or held comment are never in it. The index is Live only. Server search is the way to search a stage.

Each indexed page holds the item's title (weight A, also its Pagefind title), every text field at its weight, and every published comment the item page shows. Each text field is its own element with a `data-pagefind-weight` that keeps the ratios of PostgreSQL's default `ts_rank` weights, scaled so A is Pagefind's maximum:

| Letter | `ts_rank` weight | `data-pagefind-weight` |
|---|---|---|
| A | 1.0 | 10.0 |
| B | 0.4 | 4.0 |
| C | 0.2 | 2.0 |
| D | 0.1 | 1.0 |

A changed weight reaches the browser at the next index build. Values are indexed as plain text, never as markup.

The browser loads the index only when the `trovato_search` plugin is enabled and an index exists. When the index cannot serve the viewer or fails to load, `/search` answers from PostgreSQL, as the next section describes.

#### One engine per viewer on `/search`

For each `/search` request the server decides once which engine serves it, and does only that engine's work (`choose_engine` in `routes/search.rs`).

- **Pagefind mode.** The viewer may see exactly what the anonymous visitor the index is built for sees: not an administrator, reading Live and nothing else, with no right to their own unpublished items, no `engine=server` in the address, `pagefind-entry.json` published in the output directory, and the anonymous role holding both `access content` and `search content`. The server runs no search query and renders no results. The page carries the Scolta container and configuration, and the browser searches the index. A signed in viewer qualifies only when they hold exactly the anonymous role's permissions, because any difference may open or withhold rows or fields the index treats the other way. Group and plugin access rules are not tested, since they apply to anonymous visitors too.
- **Server mode.** Everyone else, an author with their own drafts, a stage user and an administrator among them, gets the server's results and no Pagefind, because the index cannot hold what only they may see. The page loads no Scolta script or style.

Every `/search` page carries `<meta name="robots" content="noindex">`.

Two paths lead from Pagefind mode to server mode through one flag, `engine=server`. Without JavaScript, a `noscript` meta refresh in the head, and a "Show results without JavaScript" link in the body for a browser that ignores the refresh, go to `/search?q=...&engine=server`. With JavaScript, `search-init.js` calls `location.replace` with the current address plus `engine=server` when `Scolta.init` rejects, or when Pagefind has not started within 8 seconds (`PAGEFIND_INIT_TIMEOUT_MS` in `scolta.js`). The timeout is aimed at a hung init, such as a missing `pagefind-entry.json` or WASM file, but any start slower than 8 seconds, a slow download included, is also sent to the server. A server mode pager keeps the flag when the request had it.


#### How the index is built

The index is a Pagefind 1.3.0 bundle written by the `trovato-search-index` crate: Pagefind's own tokenizer, vendored, and the file formats, written natively, so no `pagefind` binary runs and the stock `pagefind.js` reads the result. The kernel publishes it into `PAGEFIND_OUTPUT_DIR` (`./static/pagefind/` by default), which it serves at `/static/pagefind/`. Every server must see the same directory (see [../deployment/multi-server.md](../deployment/multi-server.md)).

Change detection is a queue, so nothing polls:

- Triggers on `item`, `comment` and `url_alias` put the affected item in `search_index_queue`, in the writing transaction, whoever writes: the services, pathauto, or a plugin's own SQL. One row per item, the last write wins, with a reason.
- Saving a type's search switches or a field weight queues every item of the type. Publishing a stage queues every item the publish moves or deletes.
- A plugin changing something no trigger sees, such as data its `tap_field_access` reads, calls the `search_index_enqueue` host function ([the rule](../plugin-development.md#the-static-search-index-queue-what-you-change)).

Each cron run applies the queue (`cron/search_update.rs`). It takes queued items in batches of 200, oldest first. Under the advisory lock `pg_advisory_xact_lock(hashtext('search_index'))` it renders each item, tokenizes it, frees or tombstones its old page slot, and rewrites only the word chunks its old and new words live in, plus the meta file. It then publishes the new hashed files and writes `pagefind-entry.json` last, so a browser never sees an entry that points at missing files. Files no longer referenced are deleted after 24 hours, so a tab holding an older meta keeps working. The ledger tables (page slots, term cache, chunk plan, generation) are updated in the same transaction that deletes the applied queue rows.

An edit or a comment is searchable at the next cron run, and only the files it touched are rewritten. A full build, through the page ledger in `cron/search_index.rs`, runs when:

- there is no index or no entry file yet;
- an operator asks (`trovato search rebuild`, which sets `rebuild_requested` in `pagefind_index_status`);
- tombstones pass the compaction threshold, `index_compaction_percent` (5 percent of a language's page slots by default), so one build renumbers densely;
- more than 1,000 items are queued and they are more than a quarter of the index, where a full build costs less;
- a precondition of the update fails, which is logged at `warn` with the reason.

The design record for the ledger, the update order and the measurements is [incremental-search-index.md](incremental-search-index.md#part-3-as-built).

The `trovato_search` plugin does two small things. Its migration creates `pagefind_index_status`, and having that table is the signal that the site wants the index. Its `tap_cron` reports how many items are queued.

## Ranking in the browser

`scolta.js` runs Pagefind, scores what it returns and merges the results of every query. The score of one result is:

```text
score = (pagefind_rank + recency + title_match + excerpt_match) * source_weight * type_boost * priority_boost
```

| Signal | How it works |
|---|---|
| `pagefind_rank` | Position in Pagefind's own order, scaled from 1 down to 0 |
| Recency | A boost of `recency_boost_max` that halves every `recency_half_life_days`. Past `recency_penalty_after_days` a penalty of 0.05 per extra year applies, capped at `recency_max_penalty`. With the defaults, new content gets 0.5, a year old gets 0.25, two years old 0.125 |
| Title match | `title_match_boost` scaled by how many query terms appear as whole words in the title, and `title_all_terms_multiplier` when all do |
| Excerpt match | `content_match_boost` scaled by the share of terms found as whole words in the excerpt |
| Source weight | Each query term carries a weight. A result found through an expansion term is scored against that term and, at half the term's weight, against the original query, and the higher score wins |
| Type boost | `type_boosts[type]`, 1.0 when a type has none |
| Priority pages | `priority_boost` when the normalized query contains a configured keyword as a whole word and the result's path is the configured path |

Results are de-duplicated by URL and then by near-identical titles, and the search strips stopwords before it queries Pagefind or asks for expansions.

### Which backend applies which signal

| Signal | Browser (`scolta.js`) | Server (`SearchService::search`) |
|---|---|---|
| Field weights | Yes, as `data-pagefind-weight` in the index | Yes, as `setweight` in the vector |
| Title as weight A | Yes | Yes |
| Type boost | Yes | Yes, multiplied into `ts_rank` through two arrays joined with `unnest`, in the same query |
| Priority pages | Yes | No |
| Recency boost and age penalty | Yes | No |
| Title and excerpt match boosts | Yes | No |

Recency, the match boosts and priority pages stay browser signals by design. Pagefind's results already carry the date, title and excerpt they need, and server search is the fallback and the API, not the ranked experience. A type boost is a statement about the content, so it applies in both places.

## Search settings

The ranking signals, the AI stage switches and the analytics switches are one typed model, `SearchSettings` (`crates/kernel/src/search/settings.rs`). It is stored as one JSON value under the `site_config` key `search` and edited at `/admin/config/search` (permission `administer site`). Config export carries it inside the `variable` entity like any other `site_config` row.

Every reader goes through `SearchSettings::load`, which reads the shared cache under the key `search_settings` and falls back to the database, so a search request costs no database round trip for its settings. Saving through the screen drops the cached copy. `trovato config import` and `trovato cache clear` drop it too. A value written any other way takes effect when the cached copy expires, within five minutes. A missing key means the defaults. A value that does not parse or is out of range means the defaults, with a warning in the log. The search page renders its browser configuration from the model into a `scolta-config` block.

| Setting | Default | Range |
|---|---|---|
| `recency_boost_max` | 0.5 | 0 to 10 |
| `recency_half_life_days` | 365 | 1 to 36500 |
| `recency_penalty_after_days` | 1825 | 1 to 36500 |
| `recency_max_penalty` | 0.3 | 0 to 1 |
| `title_match_boost` | 1.0 | 0 to 100 |
| `title_all_terms_multiplier` | 1.5 | 0 to 100 |
| `content_match_boost` | 0.4 | 0 to 100 |
| `excerpt_length` | 300 | 50 to 2000 |
| `results_per_page` | 10 | 1 to 100 |
| `max_pagefind_results` | 50 | 1 to 500 |
| `ai_summary_top_n` | 5 | 1 to 20 |
| `ai_summary_max_chars` | 2000 | 100 to 20000 |
| `type_boosts` | none (every type 1.0) | each 0 to 100, keyed by item type machine name |
| `priority_pages` | none | at most 50 keyword and path pairs; keyword 1 to 100 characters, path starting with `/` |
| `priority_boost` | 10.0 | 1 to 100 |
| `expand`, `summarize`, `followup` | on | |
| `max_followups` | 3 | 0 to 20 |
| `analytics_enabled` | on | |
| `analytics_retention_days` | 90 | 1 to 365 |
| `sentiment_enabled` | off | |
| `index_compaction_percent` | 5.0 | 0.5 to 50 |

`index_compaction_percent` is the share of a language's Pagefind page slots that may be tombstones (left by deleted or unpublished items and not yet reused) before cron compacts the index. See [incremental-search-index.md](incremental-search-index.md#compaction).

## The AI stages

The three stages are kernel routes under `/api/v1/search`. They are not tied to a plugin gate. Each asks for the `use ai` permission, which a default install grants to every role that may search, so an ordinary visitor gets them. A signed-in person's calls count against their token budget and an anonymous visitor's against the site level anonymous cap. They resolve the site's default Chat provider and send through `AiProviderService::chat_once`, the kernel's one send path ([ai-integration.md](ai-integration.md)).

Each endpoint reads its stage switch first and answers 404 with a short JSON error when the stage is off, before any cache or provider work, so switching a stage off stops the spending. `/followup` answers 400 to a conversation with more user turns than `max_followups` plus one (the opening question), counted on `messages`. Each message must have a user or assistant role and the last must be a user question. All three routes enforce a 64 KiB request body limit and reject queries longer than `MAX_QUERY_LENGTH`.

Rate limits apply per client in the `search_expand` (30 a minute), `search_summarize` (10) and `search_followup` (5) buckets. The beacon described below has its own `search_log` bucket (60 a minute), so in-page searches do not use up the 20 a minute that `/search` page loads get.

### Stage 1: instant results

The browser queries Pagefind and shows keyword results with no round trip. This stage needs no AI.

### Stage 2: query expansion

`POST /api/v1/search/expand` asks the Chat provider for related terms: synonyms, related concepts and alternative phrasings, specific to the site. The prompt, resolved with the site's name and slogan (`search/prompts.rs`), forbids overly generic terms. The terms go back to the browser, which runs each through Pagefind and merges the results. Semantic understanding comes from the model at read time, so no embeddings are needed.

Expansions are cached in the shared cache under a key that hashes the normalized query with the site name, the slogan and the prompt, so a rename or a prompt change makes new entries. The time to live is the `CACHE_TTL_SEARCH_EXPAND` setting, 30 days by default, because an expansion costs provider tokens and does not go stale like content. A value of 0 turns the cache off. Entries carry the tag `search_expand`. Only a real expansion is cached.

### Stage 3: summary

`POST /api/v1/search/summarize` takes the query and result URLs. The server resolves item paths and aliases, checks item and field access for the caller, and builds excerpts from up to `ai_summary_top_n` visible items within `ai_summary_max_chars`. With visible context it calls the provider and returns one JSON object, `{"summary": "..."}`, up to 500 tokens. The reply is not streamed. The prompt tells the model to answer from the excerpts only, to link only to URLs that appear in them, and to say so when they do not answer the question.

### Stage 4: follow-up

`POST /api/v1/search/followup` continues the conversation and returns `{"response": "..."}`. The browser runs further Pagefind searches for the follow-up's terms and sends their URLs. The server applies the same access checks as for a summary. Both routes reject client supplied excerpts and context. The browser renders answer links only for HTTP, HTTPS and local paths. When both `sentiment_enabled` and `analytics_enabled` are on, a successful follow-up also queues the visitor's previous exchange for classification (see below).

## Search analytics

Analytics counts what visitors search for, per UTC day, without storing anything that identifies a person. It is on by default, and its switch and retention are on `/admin/config/search`. The report is at `/admin/reports/search`.

### What is stored

| Table | Key | Counters |
|---|---|---|
| `search_query_daily` | UTC `day`, normalized `query` | `searches`, `zero_results` |
| `search_daily` | UTC `day` | `expansion_hits`, `expansion_misses`, `satisfied`, `confused`, `unmet` |

The query is stored as `search::analytics::normalize_for_analytics` leaves it: trimmed, whitespace collapsed and lowercased (the same normalization the expansion cache keys on), every email shaped token replaced by `[email]`, every number of six or more digits replaced by `[number]`, then cut to 100 characters. A number is a token made only of digits and the punctuation numbers are written with. Digits inside a word are left alone, and five digits or fewer (a postcode, a year) are kept. A query that normalizes to nothing is not recorded.

The kernel never stores an IP address, a user id, a session id, a user agent, a referrer, or a time finer than the UTC day.

### Where searches are counted

On the server, `SearchService::search` counts once per search, on its first page, with the result total. The page `/search`, `/api/v1/search` and its alias `/api/search` all take that path. `SearchService::search_unrecorded` is the same search uncounted, for callers that are not a visitor searching, such as the chat retrieval step.

In the browser, `scolta.js` posts `{query, results}` to `/api/v1/search/log` with `navigator.sendBeacon`, once per search the visitor runs, after the primary results render. It does not report a filter toggle, nor the search the page runs from its own `?q=` (the server counted that), and it reports only when the rendered configuration says analytics is on. The endpoint accepts a query of at most 500 bytes and a result count from 0 to 100,000, answers 204, and touches no database. Every expansion request counts a cache hit or a miss.

### Recording never slows a search

`SearchAnalytics::record` and `count` take a short lock on an in memory map and return. A background task flushes the map every 30 seconds and once more on shutdown, adding counts with one upsert per table, so several processes add up correctly. At most 10,000 distinct (day, query) keys wait between flushes. Past that, new queries are dropped and the number dropped is logged at the next flush. A failed flush is logged and its batch dropped. A crash loses at most one flush window.

### Retention and the report

Cron deletes rows older than `analytics_retention_days` from both tables, at most once a day across all processes (a Redis claim, `cron:search_analytics_prune`). The report covers 7, 30 or 90 days (never longer than retention): searches and zero result searches with their share, the top 25 queries, the top 25 queries that found nothing, the expansion cache hit rate, and the follow-up sentiment counts.

### Follow-up sentiment

A follow-up can be classified as satisfied, confused or unmet, asynchronously, so a high unmet rate flags a content gap without the visitor waiting. When `sentiment_enabled` and `analytics_enabled` are both on, `/api/v1/search/followup` hands the visitor's newest message and the answer before it to a bounded channel of 256 jobs and returns. One background worker, owned by `AppState` (`search::sentiment::SentimentQueue`), drains the channel. It re-reads the settings, resolves the Chat provider the way the endpoints do, sends the `CLASSIFY_SENTIMENT` prompt through the same send path, and adds the label to the day's counter. A reply that is not exactly one of the three words counts nothing and logs one warning, without the reply text. A full channel drops the job and the number dropped is logged at the next analytics flush.

The text goes to the provider and nowhere else: no table, no log line. It costs tokens on every follow-up, which is why the settings screen says so beside the switch. There is no separate model setting: the classifier uses the site's Chat provider and model. Its calls are made as an anonymous background caller under the usage source `kernel_search_sentiment`, so they count against the site level anonymous cap and appear in the usage log.

## What is indexed

By default everything an anonymous visitor can see is searchable, in both backends:

- every published item on the Live stage that the anonymous role may view;
- its title;
- every text field its type declares, at the field's weight, D when it has none. A `Link` contributes its title and never its address, and a `List` its label and not its key. Files, references, numbers, dates, booleans, telephone numbers and structured fields are not text and are not indexed;
- every published comment on it that the item page shows, at Pagefind's default weight and at D in PostgreSQL. A match in a comment is a result for the item and links to the item.

A queued item that is not searchable, such as a draft or an item anonymous visitors may not see, is taken out of the index or left out. The PostgreSQL vector needs no rebuild, because its triggers keep it current in the write's own transaction.

## Retrieval for chat

The chat endpoint uses the PostgreSQL backend for retrieval. `search_for_context` runs `search_for_question` with the viewer's own visibility, which asks with the first 32 words of a longer question. It keeps hits ranked at or above `rag_min_score`, and those of which a comment the viewer may read says a word asked for, since a comment is worth little in a rank whatever it says. It loads them, and passes each through the item and field access seam before any text reaches the prompt, so the chatbot never quotes a field the viewer may not see. See [ai-integration.md](ai-integration.md#the-chat-endpoint).

## Semantic search

Query expansion is the default way to find content a visitor's words do not literally match. Embeddings are the option for sites that outgrow it, for example millions of documents, heavy jargon mismatch, or related content features. They are stored in pgvector, searched through the `SemanticSimilarity` gather filter, and described in [ai-integration.md](ai-integration.md#embeddings-and-semantic-search). The summary and conversation layers do not depend on how results were found.

## Not built yet

An approximate vector index for large corpora is a ROADMAP.md entry ("An approximate vector index").
