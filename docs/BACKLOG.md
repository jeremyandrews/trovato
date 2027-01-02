# Kernel backlog

Every kernel finding recorded anywhere, folded into one list, checked against the
code, and classified for 1.0. [KNOWN-ISSUES.md](../KNOWN-ISSUES.md) explains the
larger items in prose and [ROADMAP.md](../ROADMAP.md) says what order they happen
in; this page is the complete ledger both of them draw from.

It exists because three projects built on Trovato each kept their own list of what
the kernel does wrong or cannot do, and none of those lists reached this
repository. Until now "what is still wrong with Trovato" could not be answered from
Trovato.

**Verified at `d3f4cd7`** (v0.102.0 plus two commits), plugin API `(0, 102)`, on
2026-09-17. Every status below cites a file and line or a commit at that revision.
A line number is where the thing is at `d3f4cd7`; the source documents' own line
numbers are often stale and are not repeated.

In short: 123 distinct findings, 89 of them open, and 23 proposed as blocking the
1.0 tag, plus 25 marked as a Ritrovo gate by the ruling of 2026-09-17. The [Tally](#tally) lists them and [Why these block 1.0](#why-these-block-10)
argues each.

## Sources

| Source | What it is | Written against |
|---|---|---|
| trovato.rs site | `docs/REPORT.md` "What was found" in [trovato-site](https://github.com/jeremyandrews/trovato-site), 22 items plus 3 site-fixable notes | v0.101.0 |
| Netgrasp | `plugins/netgrasp/FRICTION.md` in [netgrasp-trovato](https://github.com/jeremyandrews/netgrasp-trovato), 15 findings plus 9 residual bullets | text from 0.99, two findings from 0.102 |
| Argus | `plugins/argus/M1-FRICTION.md` through `M4-FRICTION.md` in [argus](https://github.com/jeremyandrews/argus), extracted from this tree at 0.104.0 | 0.99 |
| Ritrovo | `FRICTION.md` and `docs/ritrovo/STATUS.md` in [ritrovo](https://github.com/jeremyandrews/ritrovo), 34 findings and 48 blocked rows | v0.102.0 |
| This tree's plans | the open items in `ROADMAP.md` and `KNOWN-ISSUES.md` | 0.102.0 |
| AI assistant work | four candidates reported during the 0.102 assistant implementation and never written down | 0.102.0 |
| tag1.com relaunch audit | `docs/RELAUNCH-PLAN.md` section 9 in tag1consulting/tag1-trovato, the 2026-11-14 audit, six kernel findings K1 to K6 | v0.104.0 (`6177ba6`) and `main` at `7931030` |
| AgriturismoPuro demo | a holiday house demo site: room photo galleries, places to visit, a long page | v0.107.0 |

Where two sources describe one defect the row keeps every identifier. A source
identifier is how to find the original write-up; the `BL-` number is how the fixes
refer back here.

## How to read a row

**Status** is `open`, `fixed` with the commit, `partly fixed` (the row says which
half), or `cannot reproduce` (the row says what was looked for). Public history
starts at the 0.99.0 squash `2ff3a62`, so anything fixed during private development
shows as fixed at `2ff3a62`.

**Class** is the proposal for when it is fixed:

- **1.0**: blocks the 1.0 tag. The test: would a competent stranger deploying a
  public site on the released image hit it on day one, or does it contradict the
  1.0 definition in ROADMAP.md (a site can be built, configured and operated
  through the interface)? Each of these is argued in
  [Why these block 1.0](#why-these-block-10).
- **1.0.x**: should ship in a 1.0 patch or minor release. Real, but a stranger
  building a public site does not meet it on day one.
- **post**: after 1.0. A capability rather than a defect, or a defect only a
  plugin author with an unusual need meets.
- **closed**: fixed, or decided, and listed so the source documents stop being
  read as open.

**Ritrovo gate** is a fourth mark, and it stacks on top of the class rather than
replacing it. It means a row in Ritrovo's `docs/ritrovo/STATUS.md` with the status
"blocked on the kernel" waits on this finding, which by Jeremy's ruling of
2026-09-17 makes it a 1.0 blocker whatever the day-one test says. A finding can be
classed post and still be a gate; the mark wins, and the row says so, so that what
the ruling costs is visible and individual rows can be waived later by the person
who made it. Nothing is waived here. The 25 marked findings are listed in
[Ritrovo unblock order](#ritrovo-unblock-order), and the rows they unblock in
[Every blocked Ritrovo row, mapped](#every-blocked-ritrovo-row-mapped).

**Surface** says what a fix touches:

- **additive**: can land in any minor release without breaking the frozen plugin
  contract. Kernel routes, templates, middleware and config import are not the
  plugin contract; a new SDK binding for an existing WIT function is additive.
- **frozen**: the obvious fix changes the plugin contract as
  [docs/design/Versioning.md](design/Versioning.md) defines it: the WIT, the
  `trovato-sdk` crate, manifest semantics, the error vocabularies, or the
  observable behaviour of an existing host function or tap. Where an opt-in
  variant would make it additive, the row says so. See
  [Frozen-surface findings](#frozen-surface-findings).

## From the trovato.rs site

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-01 (SITE-1) | Every GET that is not a special category, HTML pages included, draws on one `api` bucket of 100 requests a minute per client, shared with the real API. Behind a proxy with `TRUSTED_PROXIES` unset, every visitor shares the proxy's bucket. Two parts of the original text no longer hold (the tag1.com relaunch audit found both at v0.104.0, rechecked at `3c0c0d9`): `/static`, the `FILES_URL` prefix and `/favicon.ico` have their own `static` bucket of 2000 a minute, and every bucket's limit can be changed with `TROVATO_RATE_LIMIT_<BUCKET>` or the `rate_limit.<bucket>` site setting, environment first, read once at startup. What is left is HTML pages in the `api` bucket and the proxy default. The per-role half (`G-API-RATE-LIMITS-FIXED`) is done: a bucket can give a role its own count (`rate_limit.<bucket>.<role>`, `TROVATO_RATE_LIMIT_<BUCKET>__<ROLE>`), an anonymous request gets the `anonymous user` count per IP and a signed-in one its roles' most generous count per user, and `login` and `register` are counted once per request (they were counted twice). The token page is `/user/tokens`. | `crates/kernel/src/middleware/rate_limit.rs:179` (`api` default), `:193` (`static` default), `:454-462,478-479` (the `static` category), `:495-498` (other GETs fall through to `api`); `crates/kernel/src/middleware/rate_limit.rs:165-167,265-290` and `crates/kernel/src/state.rs:324` (where `TROVATO_RATE_LIMIT_<BUCKET>` is read); `crates/kernel/src/state.rs:336` (static prefixes) | open (the per-role half and the token page fixed in B69 Part 1) | 1.0 | additive |
| BL-02 (SITE-2) | Nothing could write a content translation: the kernel read and overlaid `item_translation` and no route, API, config import path, host function or shipped plugin inserted into it. Two of the three write paths now exist. `POST /admin/content/{id}/translate/{lang}` saves one from the admin form with the usual `_token` protection, and a delete route withdraws it; `item_translation.<uuid>.<lang>.yml` is a config entity, so a set can ship translations and a translated site exports and re-imports. The SDK path is **not** added and is a finding: no WIT item write can carry a language, so it would need a signature change. | `crates/kernel/src/content/item_service.rs` (`save_translation`, `delete_translation`); `crates/kernel/src/routes/admin_translation.rs`; `crates/kernel/src/config_storage/direct.rs` | fixed (#94), SDK path open | 1.0, **Ritrovo gate** for the SDK path | additive |
| BL-03 (SITE-3, G-VARIABLES-DOUBLE-NAMESPACE) | `variables-get` and `variables-set` prefix every key with `plugin.{name}.` and a missing key returns the caller's default without a log line. Neither the WIT nor the SDK mentions the namespace, so a plugin cannot read a site-wide variable and an operator cannot see which key a plugin variable lives under. | `crates/kernel/src/host/variables.rs:46-48,58,106-107`; `crates/wit/kernel.wit:42-46`; `crates/plugin-sdk/src/host.rs:720-729` | partly fixed: the host now logs at warn level on the first miss per key per process, naming both the key asked for and the namespaced key it resolved to, so an operator can see where a plugin variable lives and a silent default is no longer silent. The other half is **open**: a plugin still cannot tell an unset variable from a set one, because the WIT declares `get -> string` with no `option` or `result`, and the SDK reads every negative return as a host failure — a sentinel for "unset" would make an ordinary unset variable look like a failure to every plugin already compiled. That is a contract change, so it needs an opt-in addition in a later minor: a second function returning `option<string>`, leaving `get` as it is. | 1.0.x | the log half was additive; the unset signal is frozen, and so is `get` reading outside the namespace |
| BL-04 (SITE-4) | `<html lang>` and `text_direction` were overwritten with the site default after the route set them. | `crates/kernel/src/routes/helpers.rs:211-229` | fixed `406ec63` | closed | n/a |
| BL-05 (SITE-5) | The front page never applied the translation overlay. The configured front-page item now does. The promoted-items fallback listing still takes no language (`crates/kernel/src/routes/front.rs:63,298`). | `crates/kernel/src/routes/front.rs:201-222` | fixed `406ec63`, switcher `4ff80e3` | closed | n/a |
| BL-06 (SITE-6, SITE-18 residual) | The kernel emitted relative URLs where the protocols require absolute ones: sitemap `<loc>`, the `Sitemap:` line in robots.txt, and `hreflang` alternates. The sitemap and robots.txt now build on `SITE_URL`, alternates in the sitemap included. Still open: the `hreflang` links in a page's `<head>` carry bare paths; the sitemap lists items only; and a plugin `api` route on a path a kernel route already serves makes axum panic at startup instead of being refused. The tag1.com relaunch audit saw `localhost` in the sitemap's addresses: that is `SITE_URL` left unset, which defaults to `http://localhost:{PORT}`, so the remaining symptom there is site configuration, not a kernel defect. | `crates/kernel/src/routes/sitemap.rs:117-118,138-139,155,341` (absolute, fixed); `crates/kernel/src/config.rs:639` (the `SITE_URL` default); `crates/kernel/src/routes/helpers.rs:1040-1061`, `templates/base.html:7-8` (head alternates, open); `crates/kernel/src/routes/sitemap.rs:165` (items only); `crates/kernel/src/routes/plugin_api.rs:136-177` (duplicates checked among plugins only) | partly fixed: sitemap and robots.txt at `6b5c9b0` (#84). Head `hreflang`, sitemap coverage and the route panic are **open** | 1.0 | additive |
| BL-07 (SITE-7) | The login page's "Forgot password?" linked to `/user/password-reset`, which is registered POST only and takes JSON, so it was a 405. `a48a7ec` repoints the link at `/user/recover`, which is a real HTML page, so the link no longer lands on a 405. That is all it changes: `/user/recover` runs on an inline script the enforcing CSP blocks (BL-08), the link in the reset email still returns JSON, and no part of the email reset flow is a page a browser can complete. How the reset flow should work has not been ruled on, so the row stays open. | `templates/user/login.html:39`; `crates/kernel/src/routes/password_reset.rs:33,104-121,173`; `crates/kernel/src/routes/recovery.rs` | fixed (#183): `/user/password-reset` and the mailed link are pages with CSRF-protected forms, the token is spent atomically, the mail uses the `password_reset` template, and the login link points at the page again (the link was first repointed at `a48a7ec`) | 1.0 | additive |
| BL-08 (SITE-8) | The enforcing CSP has no `'unsafe-inline'`, nonce or hash for scripts, and four stock templates depend on inline `<script>` blocks: account recovery, sessions, passkeys and admin recovery settings. (Login was the fifth; its passkey script moved to `static/js/passkey-login.js`.) Five more carry inline `on*=` handlers, two of them the `confirm()` guard on a delete, so those deletes happen without confirmation. The only workaround is `CSP_REPORT_ONLY=true`. | `crates/kernel/src/middleware/security_headers.rs:34-42`; `templates/user/recover.html:53`, `sessions.html:84`, `passkeys.html:109`, `templates/admin/recovery.html:53`; handlers in `templates/admin/field-list.html:43`, `admin/ai-providers.html:62`, `admin/tile-form.html:41`, `form/fieldset.html:6`, `elements/comments.html:60` | fixed (B85b): recovery, admin recovery and the handlers had moved to files already; the sessions and passkeys scripts are now `static/js/sessions.js` and `static/js/passkeys.js`, and `routes::template_script_tests` fails on any template with a `<script>` without `src` (JSON data blocks excepted) or an `on*=` attribute | closed | additive |
| BL-09 (SITE-9) | `mime_from_path` served every extension it did not know as `application/octet-stream` under `nosniff`, which makes a browser download a file rather than display or use it. All eight extensions the report named now have arms: `.md`, `.txt` and `.xml`, then `.webp`, `.avif`, `.pdf`, `.webmanifest` and `.otf`. An extension outside the table is still `application/octet-stream`, deliberately. | `crates/kernel/src/routes/static_files.rs`, `mime_from_path` | fixed `c4dffc5` (`.md`, `.txt`, `.xml`) and #90 (`.webp`, `.avif`, `.pdf`, `.webmanifest`, `.otf`) | closed | additive |
| BL-10 (SITE-10) | The `item` config entity could not set `promote` or `sticky` (inserted as 0), and re-import never updated `created`. The report also said `changed` is not updated; it is. Both flags are now read from the file (default false) and, with a declared `created`, updated on re-import. | `crates/kernel/src/config_storage/mod.rs:53-89`; `crates/kernel/src/config_storage/direct.rs:726-744` | fixed `d2dc666` | closed | additive |
| BL-11 (SITE-11) | A config file that omitted `created` failed to parse, and because import validates the whole set first, nothing was written. The report said only roles; tags, menu links, URL aliases, tiles and stages required it too (and all but aliases required `changed`), only items defaulted it. Every config entity now defaults both to the import time. Still open: a role's `created` is an RFC 3339 string while every other entity's is a Unix integer. | `crates/kernel/src/models/role.rs:83-88`; `crates/kernel/src/config_storage/yaml.rs:559-570`; `crates/kernel/src/models/category.rs:57`, `menu_link.rs:45`, `url_alias.rs:31`, `tile.rs:25`, `stage.rs:114` | fixed `279fef5` | closed | additive (a default); changes the documented config format if the timestamp types are unified |
| BL-12 (SITE-12) | `trovato_blog` declares `tap_item_view` in its manifest and does not export it. It is enabled by default, so every item view of any type instantiates the trovato_blog module, finds no export, and logs an ERROR. | `plugins/trovato_blog/trovato_blog.info.toml:10`; `crates/kernel/src/tap/dispatcher.rs:99-104,286-296` | fixed `e0add82` | closed | additive |
| BL-13 (SITE-13) | A menu entry with a `callback` and the default `handler_type` logs a warning at startup. 16 in-tree plugins declared 22 such entries; a default install logged 20 from 15 plugins. The report's "seventeen" matches no count. The in-tree entries no longer name a callback, and `plugin_menu_callbacks_test` fails if one does; the warning itself is unchanged for external plugins. | `crates/kernel/src/routes/plugin_api.rs:109-131`; `.callback(` in `plugins/*/src` | fixed `54cf968` | closed | additive (fix the plugins); frozen if the SDK's `MenuDefinition` default changes |
| BL-14 (SITE-14) | "`elements/comments.html` is not in the image." It is: the file exists since `2ff3a62` and the Dockerfile copies `templates/` whole (`Dockerfile:70`). The logged "not found" is what the empty fallback engine says, and the site hit that state in the same gate (see BL-85). | `templates/elements/comments.html`; `crates/kernel/src/state.rs:657-663` | cannot reproduce | closed | n/a |
| BL-15 (SITE-15) | The two content translation admin routes render `admin/content-translate-list.html` and `admin/content-translate-edit.html`, which have never existed in git history. `trovato_content_translation` is enabled by default, so both routes are mounted and return a 500 to a user allowed to translate. | `crates/kernel/src/routes/admin_translation.rs:64,103`; `crates/kernel/src/routes/mod.rs:144-148` | fixed `dcb7b35`: both templates exist and both routes render. The Ritrovo gate this row carried is satisfied; Ritrovo row 38.3 still waits on BL-02, the write path, which is where that mark now lives | closed | additive |
| BL-16 (SITE-16) | A themed plugin response's `title` reaches `<title>` and no heading, so every themed plugin page ships without an `<h1>`. The SDK documents the field as "the `<title>` and the page heading", so this breaks a written promise. | `templates/page.html:71-107`; `crates/plugin-sdk/src/types.rs:913-917`; `crates/kernel/src/theme/engine.rs:826-848` | fixed `c96858e` | closed | additive |
| BL-17 (SITE-17) | `track_request_timing` (a `Server-Timing` header and slow-request logging) was applied to no router, so `QUERY_SLOW_THRESHOLD_MS` did nothing, and the module advertised a `query-profiler` feature `Cargo.toml` does not define. It is now applied outermost in `main.rs` and the module docs describe what it measures. | `crates/kernel/src/middleware/query_profiler.rs:50-74`; `crates/kernel/Cargo.toml:72-73` | fixed `28a029b` | closed | additive |
| BL-18 (SITE-18) | `build_hreflang_links` was reachable only from its tests. It is now called from the item and front routes. The relative hrefs it produces are part of BL-06. | `crates/kernel/src/routes/item.rs:760-767`; `crates/kernel/src/routes/front.rs:265-272` | fixed `22b1d74`, front page `4ff80e3` | closed | n/a |
| BL-19 (SITE-19, G-SDK-NO-ITEM, G-ITEM-API-NO-DELETE-BINDING, AI-2) | `item-api` declares four functions (`get-item`, `save-item`, `delete-item`, `query-items`) and the SDK binds none of them. Argus and Netgrasp hand-roll the same FFI. The SDK's error documentation lists -1 to -3 while the host also returns -10, -12, -13 and -14. The report said two functions and no users; both are wrong. | `crates/wit/kernel.wit:7-19`; `crates/plugin-sdk/src/host.rs:27-162`; `crates/plugin-sdk/src/host_errors.rs:58-75`; `plugins/argus/src/item_host.rs` in [argus](https://github.com/jeremyandrews/argus) | fixed (#163): the SDK binds all four functions and `host_errors` documents every code they return | 1.0.x | additive |
| BL-20 (SITE-20) | The Tera `markdown` filter cleans with ammonia's defaults, which strip `class` from `<code>`, so a fenced block loses its language hint and cannot be highlighted. | `crates/kernel/src/theme/engine.rs:430-457` | open | 1.0.x | additive |
| BL-21 (SITE-21) | Body field naming is split. The kernel's `page` type has `body` and `trovato_blog` has `field_body`, and every reader was written against one name, so each rendered nothing for half the site's content. #90 gives the kernel one helper, `content::body_field`, that reads both names in that order, and routes the promoted-items renderer, page metadata, the feed description, pagefind and the `ts_headline` snippet source through it. What is left: the stock blog listing template still reads `body` alone (#81 changes it to `field_body` and is open, so a blog teaser in the listing is still empty), `trovato_seo` reads `field_body` alone, and the naming split itself remains — renaming either field is a content migration for `item.fields`, `search_field_config` and every plugin reading the other name. | `crates/kernel/src/content/body_field.rs`; `crates/kernel/migrations/20260212000004_create_item_types.sql:37`; `plugins/trovato_blog/src/lib.rs:19`; `templates/gather/query--blog_listing.html:21-27` (open); `plugins/trovato_seo/src/lib.rs:59-62` (open) | partly fixed: the kernel readers at #90. The listing template, `trovato_seo` and the naming split are **open** | 1.0 | additive (read both names); a data change if a field is renamed |
| BL-22 (SITE-22) | Gather cannot link to a friendly URL: relationships join on column equality, includes match plain fields, no Tera filter resolves an alias, and the `RelationshipHandler` extension point is never consulted. Every stock listing links to `/item/{uuid}`, and that address serves 200 rather than redirecting to the alias. | `crates/kernel/src/gather/query_builder.rs:463-484`; `crates/kernel/src/gather/extension.rs:254-259,380-386`; `templates/gather/row.html:4`; `templates/gather/query--blog_listing.html:15,30` | fixed in #85 (`resolve_row_urls`), held in a browser by `tests/admin-a11y/specs/listing-alias.spec.mjs` (B377). Decision: `/item/{uuid}` stays a 200 with a canonical link to the alias, with no redirect, so admin and API links by id keep working; the unused `RelationshipHandler` was removed (B377) | closed | n/a |
| BL-23 (site-fixable 1) | `trovato_contact` renders validation errors as a plain list above the form, with no `role="alert"`, `aria-invalid` or `aria-describedby`, and its errors carry no field key to associate. The report called this site-fixable; a site can only wrap the plugin's markup, so it belongs here. | `plugins/trovato_contact/src/lib.rs:107-131,229-253` | open | 1.0.x | additive |
| BL-24 (site-fixable 2) | The `filtered_html` format allows no `span` and no `class` on `code` or `pre`, so highlighted code is flattened to text. | `crates/kernel/src/content/filter.rs:136-179,205-210` | open | 1.0.x | additive |

The report's third site-fixable note (no `hreflang` alternates) is BL-18 and BL-06:
on 0.102.0 the theme has the language, `requested_path` and
`available_translations`.

## From Netgrasp

Netgrasp's `FRICTION.md` says it was verified at `KERNEL_API_VERSION (1,0)`, which
no public revision has ever been. Apart from that header and the two findings added
for 0.102, its text is the copy that lived in this tree at `2ff3a62`, which is why
five of its "residual" findings describe defects 0.99.0 had already fixed. Each
such row says so.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-25 (G-SAVE-ITEM-BYPASSES-SERVICE, AI-1) | `save-item` and `delete-item` call the `Item` model directly, so a plugin's item write fires no `tap_item_presave`, `tap_item_insert`, `tap_item_update`, `tap_item_update_index` or `tap_item_delete`, and runs no access check. `delete-item` returns 0 for an item that does not exist. The embedding half of the finding is fixed: a plugin save enqueues an embed job. This is deliberate (the module doc cites re-entrancy) and undocumented at the WIT. | `crates/kernel/src/host/item.rs:1-6,186,217,222,281,283`; `crates/kernel/src/content/item_service.rs:368,399,655,832` | fixed (#163): writes go through `ItemService`, so every tap fires and the gates apply; `delete-item` on a missing id returns `ERR_ITEM_NOT_FOUND`. Embedding was fixed at `2ff3a62` | post, **Ritrovo gate** | frozen; an opt-in save through the service, and a WIT note now, are additive |
| BL-26 (G-SAVE-ITEM-BYPASSES-SERVICE) | The same direct path skips `ItemService`'s cache invalidation and file-reference sync, so after a plugin updates or deletes an item a page can serve the old or deleted item for up to `CACHE_TTL_ITEMS` (300 s by default). | `crates/kernel/src/host/item.rs:186,217,281`; `crates/kernel/src/content/item_service.rs:409,416-431,665,668,842`; `crates/kernel/src/config.rs:50` | fixed (#163): the service invalidates the item cache and syncs file references on a plugin write | 1.0.x | additive |
| BL-27 (G-EMBED-OPTOUT-IS-NOT-AN-OPTOUT) | `EmbedPolicy` chooses synchronous or asynchronous embedding and has no "never" state, and a manifest cannot declare a policy for its types. The plugin save path also ignores the policy and does not check a provider is configured. Netgrasp's "the cost is moot today" rests on the embedding claim that is no longer true: plugin-written items are embedded now. | `crates/kernel/src/services/embed_index.rs:62-94`; `crates/kernel/src/content/item_service.rs:724,734-751`; `crates/kernel/src/host/item.rs:42-45` | open | post | additive |
| BL-28 (G-TWO-WRITER-NO-CONTRACT) | The database allowlist is per table, so no manifest can say a column belongs to another writer, and `raw_sql` reaches any table the database role can. | `crates/kernel/src/plugin/db_policy.rs:177`; `crates/kernel/src/plugin/info_parser.rs:183,190-196` | partly fixed (B365): the kernel's tables are closed to structured calls and raw SQL apart from single listed exceptions; a column of a shared table still cannot be declared as another writer's | post | additive |
| BL-29 (G-NO-RECORD-WRITE-SURFACE, Argus record admin residual) | Record-type admin is list and view only. A plugin can now serve its own edit form through `tap_api`, which Netgrasp's text predates. | `crates/kernel/src/routes/admin_record_type.rs:196-200` | open | post | additive |
| BL-30 (G-NO-GATHER-AGGREGATION, Argus M3) | `QueryDefinition` has no grouping or aggregate projection and no tile type computes a number, so a count is a pager total over a list. | `crates/kernel/src/gather/types.rs:15-60`; `crates/kernel/src/services/tile.rs:79-120` | partly fixed (B80.3): `group_by`, `aggregates`, `having` and `distinct` on a non-content base; on content they are refused, and counting what a viewer may see per group stays open | post | additive |
| BL-31 (G-EXPOSED-FILTER-NO-MATCH-ALL, Argus M3) | A blank exposed filter produced `= ''` and a 500 over a uuid column. Unanswered exposed filters are now dropped for every operator except the null checks. Netgrasp still lists it as residual. | `crates/kernel/src/gather/gather_service.rs:1086-1137` | fixed `2ff3a62` | closed | n/a |
| BL-32 (G-DISPLAY-CONFIG-CANNOT-STYLE-A-ROW) | A gather's display configuration has no per-row conditional class. | `crates/kernel/src/gather/types.rs:464-508` | open | post | additive |
| BL-33 (G-USER-API-NO-ADMIN-BYPASS) | The kernel had two notions of administrator. `require_admin` and `require_permission` read the `users.is_admin` column; `UserContext::is_admin` read whether the permission list held the string `administer site`, which the context builder pushed in for a column administrator. So a role granted `administer site` passed every context bypass and was still refused on the admin screens, while a column administrator's plugin-side permission set was the marker rather than their roles, so `current-user-has-permission` — a literal membership test — refused them everything else. The column now travels on `UserContext` as itself, nothing is added to a permission set, and the new `UserContext::can` is the effective question that the call sites and the host function both ask. `administer site` is an ordinary permission: it opens the structure and configuration screens #92 gated on it and nothing else. **Behaviour change**, recorded in `UPGRADING.md`. Additive: no WIT signature change, no new host function, no API version bump, no migration. | `crates/kernel/src/tap/request_state.rs` (`can`, `is_admin`); `crates/kernel/src/permissions.rs:context_from_permissions`; `crates/kernel/src/host/user.rs`; `UPGRADING.md` | fixed (#96) | closed | n/a |
| BL-34 (G-SDK-NO-ESCAPE, Argus M3) | The SDK exports no HTML escaping helper, so plugins each write one (Argus, Netgrasp, `trovato_contact`, `trovato_book`, `trovato_seo`, `test_plugin_api`), and the SDK's own doc example calls an `escape_html` it does not provide. | `crates/plugin-sdk/src/types.rs:824`; `crates/kernel/src/routes/helpers.rs:903` (the kernel's private copy) | open | 1.0.x | additive |
| BL-35 (G-VIEW-OUTPUT-JSON-ENCODED, Argus M3, AI-4) | `tap_item_view` HTML reached the page as a JSON string literal. The macro still serializes a `String` return, and the kernel now decodes it before appending. Netgrasp's pinning test inspects raw dispatcher output, so it cannot see the fix. | `crates/kernel/src/content/item_service.rs:56-71,586-590`; `crates/plugin-sdk-macros/src/lib.rs:158` | fixed `2ff3a62` | closed | n/a |
| BL-36 (G-DB-HOST-TYPE-COVERAGE) | The `db` host decodes nine Postgres types and falls through to `try_get::<String>().ok()`, so `timestamptz`, `numeric`, `date`, `inet`, `bytea` and arrays arrive as `null`, indistinguishable from a real null. The gather path renders the same column as an ISO string. Netgrasp's pinning test exercises a copy of the function, not the kernel's. | `crates/kernel/src/host/db.rs:104-161` (fall-through `:151-156`); `crates/kernel/src/gather/gather_service.rs:834,858` | open | 1.0.x | frozen; an opt-in typed decode is additive |
| BL-37 (G-RECORD-ID-MUST-BE-UUID) | The record view route took a uuid path parameter, so bigint-keyed records could be listed and not opened. It now compares `{id_column}::text`. `info_parser.rs:81` still documents "a UUID primary key". | `crates/kernel/src/routes/admin_record_type.rs:115-146` | fixed `3c98c74` | closed | n/a |
| BL-38 (G-RECORD-STRUCTURAL-COLUMNS-UNVALIDATED) | `created_column` and `changed_column` default to columns most external tables lack, nothing checks a declared column exists, and the record list orders by `changed_column`, so an omitted field registers cleanly and 500s when opened. | `crates/kernel/src/plugin/info_parser.rs:115-120`; `crates/kernel/src/routes/admin_record_type.rs:83-86`; `crates/kernel/src/content/record_type.rs:173-200` | open | post | additive as a startup check; frozen if the defaults are removed |
| BL-39 (G-ITEM-NO-MERGE, Argus M2) | A `save-item` update that supplies `fields` replaces the whole object; there is no partial update. | `crates/kernel/src/models/item.rs:326` | open | post | frozen as a default; an opt-in merge key is additive |
| BL-40 (G-DB-NO-TX, Argus M2) | The `db` interface has no transaction. Each statement runs in its own, and semicolons are refused. | `crates/wit/kernel.wit:33-40`; `crates/kernel/src/host/db.rs:71-73,195-222` | open | post | additive |
| BL-41 (G-ADMIN-UI-IS-ADMIN-ONLY, Argus M3) | Every admin handler gated on `require_admin`, which checks `users.is_admin`, while the JSON item routes check `create {type} content`. A role granted content permissions could use the API and not the screens. All 111 call sites across 17 route files now check a declared permission, and `/admin/content/add/{type}` checks the same per-type string `/item/add/{type}` does. `/admin/plugins` keeps `require_admin` by design. The admin content edit form and its save still required `edit any content` until B502 (pull request #548), which made them follow the item's own edit decision. | `docs/admin-permissions.md`; `crates/kernel/src/routes/helpers.rs:101-131` | fixed (#92) | closed | n/a |
| BL-42 (G-NO-PRESAVE-VETO, Argus M3) | `tap_item_presave` can rewrite `fields` and cannot refuse a save, so plugin validation becomes silent coercion. `tap-form-validate` is declared and not dispatched from the admin content route. B71 Part 3 dispatches `tap_form_validate` from every item form and the profile form, and a plugin can refuse a form save with a field error; the presave veto for saves that do not come through a form is still open. | `crates/kernel/src/content/item_service.rs:353-390,613-644` | open | post, **Ritrovo gate** | additive |
| BL-43 (G-ITEM-FORM-MISMATCH, Argus M3) | The two item form stacks disagreed about the post encoding and the stored shape, so a `RecordReference` lost its value on edit. Both now accept either shape. What remains is usability: the admin form renders a reference as a text box for a pasted uuid. | `crates/kernel/src/routes/item.rs:127-300`; `crates/kernel/src/content/form.rs:542-564`; `templates/admin/content-form.html:102-105` | fixed `2ff3a62` | closed | n/a |
| BL-44 (G-NO-PLUGIN-HTTP, Argus M3) | A plugin could not serve an HTTP request. Menu entries with `handler_type = "api"` now dispatch `tap_api` with services and the user. | `crates/kernel/src/routes/plugin_api.rs:357`; `crates/kernel/src/menu/registry.rs:32` | fixed `2ff3a62` | closed | n/a |
| BL-45 (64 KB tap buffer, Argus M1, B181) | Tap input and SDK tap output were both capped at 65536 bytes: input because the dispatcher wrote it at a hardcoded offset 0 in the plugin's own memory (safe only because a fresh module's first page happened to be free, which stops being provably true at any larger size); output because the `#[plugin_tap]` macro wrote it into a `static mut [u8; 65536]`. Both now go through one shared ceiling, `trovato_sdk::abi::PLUGIN_IO_MAX_BYTES` (8 MiB): the plugin exports an allocator (`__trovato_alloc`) the host asks for input scratch space instead of guessing an offset, and output is leaked from the plugin's own allocation instead of a fixed-size static buffer. Additive, not the break "frozen" recorded: the allocator export's presence is the compatibility signal, so a plugin compiled before this change has no such export and keeps running the old offset-0/64 KiB protocol unchanged, while a plugin rebuilt against the current SDK gets the larger ceiling with no manifest version bump. | `crates/plugin-sdk/src/abi.rs`; `crates/kernel/src/tap/dispatcher.rs` (`call_export_function`); `crates/plugin-sdk-macros/src/lib.rs` (`write_output`) | fixed (B181-4) | closed | additive (new allocator export; old `.wasm` unaffected) |
| BL-46 (cron cadence external only, Argus M1 to M4) | Only `POST /cron/{key}` ran `tap_cron`; the in-process runner drained queues and never dispatched it. The stock `docker-compose.yml` gave the main service no cron poker, and no install document mentioned one, so `trovato_scheduled_publishing`, enabled by default, silently never published. A built-in scheduler now calls `CronService::run` on its own cadence (`cron_interval_secs` in `site_config`, default 300 seconds, 0 turns it off), read fresh every tick so a change applies without a restart; it shares the exact same Redis lock as `/cron/{key}` and the admin "Run now" control, so whichever lands first in a window runs and the others are skipped. `/cron/{key}` is unchanged and still works for a site that configures an external caller. | `crates/kernel/src/cron/mod.rs` (`CronSchedulerConfig`, `CronService::run_scheduler`); `crates/kernel/src/main.rs` (scheduler spawn) | fixed (B178) | closed | additive |
| BL-47 (5 s statement timeout, Argus M1) | Plugin SQL runs under a fixed 5000 ms statement timeout. | `crates/kernel/src/host/db.rs:19,201-203` | open | post | additive |

## From Argus

Rows already carried above from Netgrasp are not repeated: G-ITEM-NO-MERGE (BL-39),
G-SDK-NO-ITEM (BL-19), G-DB-NO-TX (BL-40), G-NO-PRESAVE-VETO (BL-42),
G-NO-GATHER-AGGREGATION (BL-30), G-ADMIN-UI-IS-ADMIN-ONLY (BL-41), G-SDK-NO-ESCAPE
(BL-34), G-VARIABLES-DOUBLE-NAMESPACE (BL-03), G-NO-PLUGIN-HTTP (BL-44),
G-VIEW-OUTPUT-JSON-ENCODED (BL-35), G-ITEM-FORM-MISMATCH (BL-43),
G-EXPOSED-FILTER-NO-MATCH-ALL (BL-31), the read-only record admin (BL-29), the 64 KB
buffer (BL-45), external cron (BL-46) and the statement timeout (BL-47).

Every closure the M1, M2 and M3 status notes claim holds in the code. The M3 note
misses one, G-COMMENTS-UNRENDERED, fixed later. `M4-FRICTION.md` has no status note,
and the first three items of its closing "Remaining gaps before this is sellable"
are stale: the kernel routes embedding requests (BL-54), a plugin save enqueues an
embed job (BL-56), and a plugin can serve a reader write path (BL-44). Its fourth
item, delegated administration (BL-41), still stands.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-48 (G-HTTP-META) | The streaming `http-open` returned a bare handle, so conditional GET was impossible on the streaming path. It now returns status and headers. | `crates/wit/kernel.wit:156`; `crates/kernel/src/host/http.rs:613,636` | fixed `2ff3a62` | closed | n/a |
| BL-49 (G-COST-OPAQUE) | A plugin could not read its own AI cost. `AiResponse.cost_estimate` now carries it. | `crates/plugin-sdk/src/types.rs:1351`; `crates/kernel/src/host/ai.rs:892` | fixed `2ff3a62` | closed | n/a |
| BL-50 (G-QUEUE-RETRY-SIGNAL) | The dispatcher discarded worker error text and the queue could only retry. Workers can now return a reason and opt into immediate dead lettering. | `crates/kernel/src/cron/mod.rs`, `crates/plugin-sdk/src/lib.rs` | fixed ([#426](https://github.com/jeremyandrews/trovato/pull/426), `148278ce`) | closed | additive |
| BL-51 (G-SSRF-LOCAL, G-SSRF-NO-TEST-ALLOWANCE) | The `http` host blocks loopback, private ranges and internal hostnames at the URL and again in the resolver, with no allowance of any kind, so no automated test on one machine can exercise a plugin's outbound success path. | `crates/kernel/src/host/http.rs:360-386,416,524-575` | open | 1.0.x | additive |
| BL-52 (150 s background epoch) | Background taps get 150 s and others 10 s. | `crates/kernel/src/plugin/limits.rs:59,62` | open | post | additive |
| BL-53 (256 KB SDK output buffer) | SDK host call results are capped at 256 KB. | `crates/plugin-sdk/src/host.rs:13` | open | post | additive |
| BL-54 (G-AI-EMBED-UNROUTED) | `ai-request` served an embedding request as a chat completion. It now branches on the operation. | `crates/kernel/src/host/ai.rs:175-199,307-360` | fixed `2ff3a62` | closed | n/a |
| BL-55 (G-QUEUE-CONCURRENCY-COLLAPSED) | The drain takes the largest `concurrency` a plugin declares across all its queues and applies it to every job, and claims without filtering by queue, so a stage declared serial runs four wide. `docs/plugin-queue.md:64-68` says concurrency "is now honored" without saying it is per plugin; the commit message of `d3f4cd7` calls per-plugin the documented model. Whether this is a defect or a documentation gap is itself undecided. | `crates/kernel/src/cron/mod.rs:49,179-193,981,1093-1139` | open | 1.0.x | frozen if the existing key gains per-queue meaning; documentation now and an opt-in per-queue key are additive |
| BL-56 (G-ITEM-NO-EMBED) | A plugin-created item was never embedded. `save-item` now enqueues an embed job after every successful write. | `crates/kernel/src/host/item.rs:52-70,222` | fixed `2ff3a62` | closed | n/a |
| BL-57 (G-AI-BASEURL-UNCHECKED, AI-3) | Provider base URL policy is inconsistent, in both directions. `validate_base_url` runs only in the admin form, `embed` and `test_connection`; the plugin `ai-request` path (chat and embedding), the chatbot, AI search, AI assist and assistant tool calling do not call it, `save_provider` does not, and the AI HTTP client has no resolver fence. The check itself is string-only (a hostname resolving to a private address passes) and misses bracketed IPv6 literals. Meanwhile the admin form rejects `localhost` with no allowance, although `docs/design/ai-integration.md:371` describes a local model as "a base_url pointing to localhost". | `crates/kernel/src/services/ai_provider.rs:394-424,475-478,578-593,803,876`; `crates/kernel/src/host/ai.rs:175-217`; `crates/kernel/src/services/ai_chat.rs:494,534`; `crates/kernel/src/services/ai_tools.rs:232`; `crates/kernel/src/routes/admin_ai_provider.rs:256,436` | open (the send-time half closed by B89: every AI send goes through `AiProviderService::chat_once`, `chat_stream` or `embed_with`, each of which calls `validate_base_url`; `save_provider` still does not) | 1.0 | additive (kernel policy; a site with a private base URL sees `ai-request` refused, which is the point) |
| BL-58 (G-COMMENTS-UNRENDERED) | The comment API and template existed and nothing rendered them. Item pages now render the thread and the form works. | `crates/kernel/src/routes/item.rs:778-788`; `crates/kernel/src/routes/comment.rs:940-1006` | fixed `76a5256` | closed | n/a |
| BL-59 (G-ITEM-NO-CREATE-WITH-ID) | A non-nil `id` in a `save-item` payload always means update; if no such item exists nothing is created and the host returns `null`. The WIT documents `save-item` as "insert or update based on whether id exists", which the code does not do. | `crates/kernel/src/host/item.rs:163-186,235-244`; `crates/wit/kernel.wit:11` | open | 1.0.x | frozen either way (the code or its documented contract changes); an opt-in create flag is additive |
| BL-60 (G-CSRF-NO-BEARER-BYPASS) | Decided rather than deferred: a bearer-authenticated plugin API write needs no CSRF token, a cookie session still does. | `crates/kernel/src/routes/plugin_api.rs:249-251,294-310` | fixed `2ff3a62` | closed | n/a |
| BL-61 (G-QUERY-RAW-FIRST-KEYWORD) | The `query-raw` read-only guard checks only that the first keyword is `SELECT` or `WITH`, so a data-modifying CTE writes through it. Argus depends on that for its two atomic claims. Not privilege escalation, since `raw_sql` already grants `execute-raw`, but the SDK documents the function as SELECT-only. | `crates/kernel/src/host/db.rs:40-68,169`; `crates/plugin-sdk/src/host.rs:208-210`; `plugins/argus/src/notify_ports.rs:285,385` in [argus](https://github.com/jeremyandrews/argus) | fixed (#125, `323e873`): each statement is parsed as a tree and `query-raw` runs in `BEGIN READ ONLY`, so a writing CTE is refused; `crates/kernel/tests/raw_sql_read_gate_test.rs` shows the server refusing one with SQLSTATE 25006 (B80.1) | closed | frozen if tightened (and it breaks Argus); documenting it, or a strict variant, is additive |
| BL-62 (G-QUEUE-NO-INTROSPECTION) | No host function reads queue state, so a plugin asks about its own backlog by reading `plugin_queue` through `raw_sql`. | `crates/wit/kernel.wit:177-190` | open | post | additive |
| BL-63 (G-NO-PLUGIN-TIMER) | Nothing tells a plugin author there is no sleep and the queue's `delay` is the only timer. `docs/plugin-development.md` has no epoch note to put it beside. | `docs/plugin-development.md`; `docs/plugin-queue.md:35,88` | open | 1.0.x | additive (documentation) |
| BL-64 (G-ITEM-QUERY-NO-ORDER) | `query-items` does order, by `changed DESC`, but documents no order, and `changed` is whole seconds with no tiebreaker, so paging is unstable within a second and across any update. | `crates/kernel/src/models/item.rs:45,512-516`; `crates/wit/kernel.wit:17-18` | fixed (B80.2): `changed DESC, id DESC`, documented in the WIT; listings move to `query.run` | 1.0.x | additive (a tiebreaker, documentation, an opt-in `order_by`); frozen if the default order changes |
| BL-65 (M4 migration list, generalised) | Nothing compares a plugin's `[migrations] files` list with the files in its `migrations/` directory, so an unlisted migration is silently never run. Argus shipped a milestone that way. | `crates/kernel/src/plugin/info_parser.rs:521-545`; `crates/kernel/src/plugin/migration.rs:41-80` | open | 1.0.x | additive as a warning; frozen as an error |

## Already in ROADMAP.md and KNOWN-ISSUES.md

Verifying these found four places where KNOWN-ISSUES.md described the code wrongly.
They are corrected in the same change as this page and noted in the rows (BL-68,
BL-69, BL-72, BL-81). Two entries there are not listed as findings: the lettre and
rsa advisory suppressions, whose vulnerable code is not compiled, and the note that
the local test run is a stronger gate than CI, which is advice rather than a defect.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-66 (security review) | The security findings from private development were fixed by their author and never independently re-verified. Nothing in the tree records a review; `docs/security-audit.md` is the cargo-audit suppression policy. | `KNOWN-ISSUES.md` "Security"; `ROADMAP.md` "Security review, in public" | open | post | n/a (process) |
| BL-67 (page-builder CSS) | The page-builder sanitizer allowed the `style` attribute wholesale; the TODO was to restrict it to a property allowlist. It now allows no `style` at all (A13b): the four standard components that wrote one from a prop (Hero, Call to Action, Section, Columns) take a declared variant instead, a component's classes come only from its declared list, and the TODO is gone. What is left: the page builder's output no longer needs `'unsafe-inline'`, but the stock templates still do, so dropping it from `style-src` is BL-68's half; and if a site ever needs a CSS property per component (a custom colour), that would be a declared, validated field rendered into a class or a nonce'd sheet, not a property allowlist. `trovato_page_builder` is off by default. | `crates/kernel/src/content/page_builder.rs` (`build_sanitizer`) | partly fixed (A13b) | 1.0 | additive; may refuse stored content that uses other properties |
| BL-68 (CSP `style-src`) | `style-src` kept `'unsafe-inline'`. The row's count (305 attributes, 22 blocks) was never independently verified and was wrong: the real count at B134 was 179 inline `style=` attributes across the stock `templates/user/`, `templates/form/` and `templates/elements/comments.html`, 21 more built by `static/js/scolta.js`, `media-picker.js` and `ai-admin.js` as markup strings, 10 in `crates/kernel/src/routes/install.rs` and `middleware/error_page.rs`'s fallback page, and three `<style>` blocks (`templates/form/file-upload.html`, the installer page in `crates/kernel/src/routes/install.rs`, and the group pages' `STYLE` constant in `plugins/trovato_groups/src/lib.rs`) — the admin templates this row and BL-08 once named (`dashboard.html`, `ai-assistant.html`, `recovery.html`, `ai-providers.html`, `field-list.html`, `search-config.html`) already carried none. Every static declaration moved to the stylesheet for its area (`theme.css`, `forms.css`, `scolta.css`, `media-picker.css`, a new `install.css`; the group pages' rules went to `base.css`); the one genuinely data-driven value (a comment thread's indent) became a class picked by a clamped depth, never a nonce; every element a script toggled visibility on took the `hidden` attribute instead of `style="display: none"` in its initial markup, which needed no change to the `.hidden`/`.style.display` CSSOM calls already toggling it (two call sites in `static/js/media-picker.js` did rely on restoring `style.display = ''` to reveal an element next to a conflicting `display` rule, which `hidden`'s UA default would have then still hidden; those became `.hidden = false` instead, matching the convention most of `static/js/` already used). `error_page.rs`'s fallback page — the one rendered when the theme itself cannot — links `base.css` and takes its old centred layout from a `main.error-fallback` rule there; the one named difference is that the sheet's `body` rule now also applies to that page. No `<style>` block varies per response, so none needed a nonce. | `crates/kernel/src/middleware/security_headers.rs` (`DEFAULT_CSP`) | fixed (B134) | closed | additive to the plugin contract: a theme or plugin fragment that still emits `style=` keeps rendering, with that attribute silently ignored, same as `CHANGELOG.md`/`UPGRADING.md` describe |
| BL-69 (`tap_perm`) | `tap_perm` was declared and never dispatched, so the kernel knew no plugin's permissions: config import refused one no role already held, and the permission grid could not show or grant one. It is now dispatched at boot and stored in `plugin_permission`, the grid renders each with the plugin that declared it, and config import accepts a declared name. A plugin enabled while the server runs registers on the next restart, which KNOWN-ISSUES.md records. | `crates/kernel/src/plugin/permission_registry.rs`; `crates/kernel/src/state.rs`; `crates/kernel/src/config_storage/yaml.rs` | fixed (#93) | closed | n/a |
| BL-70 (theme taps) | `tap_theme` and `tap_preprocess_item` are declared and not dispatched, each pending a decision about its semantics. The pinning test covers these and the three other taps the kernel never calls, and fails when the kernel names one anywhere but in its list of known taps. | `crates/wit/kernel.wit`; `crates/kernel/tests/plugin_surfaces_test.rs` | open | post | additive, though the preprocess overwrite rules are permanent once shipped |
| BL-71 (test isolation) | Some tests were said to fail on a second run against the same database. The concrete cases (fixed WebAuthn usernames) were fixed in `a4fcc7a`, and spot checks of the remaining fixed-name tests found them cleaning up after themselves. Two consecutive full runs on one database would settle it. | `ROADMAP.md` "Test isolation" | cannot reproduce | 1.0.x | n/a |
| BL-72 (plugin mail) | Described as "a plugin's mail from a cron tap is not rate-limited". The real state: background dispatch has no email service, so plugin mail from `tap_cron` or `tap_queue_worker` always fails with `ERR_MAIL_NOT_CONFIGURED` and logs that SMTP is not configured even when it is. The web path is limited per client IP. | `crates/kernel/src/tap/request_state.rs:193-211`; `crates/kernel/src/cron/mod.rs:748-757`; `crates/kernel/src/host/mail.rs:115-121` | fixed (#180): `tap_cron`, `tap_queue_worker` and `tap_install` carry the one shared `EmailService`, so background mail sends, bounded by the per-plugin `mail` bucket | 1.0.x, **Ritrovo gate** | frozen if background mail starts sending (an existing function's behaviour changes); a truthful error and log line are additive |
| BL-73 (committed binary) | `plugins/ritrovo_importer/ritrovo_importer.wasm` is committed with no manifest, so the loader skips it; its only consumer is the paired-consumer test. | `plugins/ritrovo_importer/` | open | 1.0 | n/a |
| BL-74 (tutorial part 2) | `docs/tutorial/part-02-ritrovo-importer.md` tells the reader to build a package that is not a workspace member, to read source that is not in the tree, and that the manifest enables the plugin by default. | `docs/tutorial/part-02-ritrovo-importer.md:76,83,92,428` | open | 1.0 | n/a (documentation) |
| BL-75 (quick-xml advisories) | RUSTSEC-2026-0194 and -0195 were suppressed while plist 1.8.0 pinned quick-xml 0.38.4. quick-xml is now 0.42 in `Cargo.lock`, neither advisory matches, and both suppressions are removed, together with the other entries whose review dates had lapsed (RUSTSEC-2023-0071, -2026-0141). The ignore list is empty. | `.cargo/audit.toml` | fixed (sqlx 0.9.1 upgrade) | closed | n/a |
| BL-76 (rmcp) | rmcp is on 3.10, past the fix for RUSTSEC-2026-0189, and the Streamable HTTP server transport is now compiled into the kernel (B419f). The kernel validates `Origin` against the site's hosts itself, and not `Host`: a client that is not a browser sends no `Origin`, and a browser that does is held to the site's own. | `crates/kernel/Cargo.toml`; `crates/kernel/src/routes/mcp.rs` | fixed | 1.0.x | additive to the plugin contract |
| BL-77 (pre-freeze manifests) | The compatibility check has no floor, so `api_version = "0.2"` passes at `(0, 102)`. The 1.0 tag ends it by construction, since the major must match, and in the same stroke refuses every plugin still declaring a 0.x API, in or out of tree. | `crates/kernel/src/plugin/info_parser.rs:635-680,1097-1105` | open | post | frozen |
| BL-78 (registry) | There is no plugin package format, install from a URL, or index. | `KNOWN-ISSUES.md` "There is no plugin registry" | open | post | additive |
| BL-79 (vector index) | Semantic similarity is exact; the ivfflat index is commented out. | `crates/kernel/migrations/20260402000001_create_item_embeddings.sql:42-43` | open | post | additive |
| BL-80 (forward-only migrations) | No down migrations and no rollback. | `crates/kernel/migrations/`; `crates/kernel/src/migrate.rs`; `UPGRADING.md` "Rolling back" | open, narrowed (BG10): a release is rolled back by redeploying the previous image or binary, which runs on the newer schema because every migration keeps the previous release working (expand, then contract, checked by `migration_rule`) and unknown newer migrations are accepted unless named incompatible. Rolling back the schema itself, and down migrations, stay out of scope | post | additive |
| BL-81 (template reload) | KNOWN-ISSUES.md described a development-only filesystem watch. There is none: `ThemeEngine::reload` has no caller, so every template change needs a restart in every mode. | `crates/kernel/src/theme/engine.rs:871` | open | post | additive |
| BL-82 (`robots_txt_custom`) | The one kernel variable with no screen and no recorded reason; it is settable only by config import. | `crates/kernel/src/routes/sitemap.rs:132`; `KNOWN-ISSUES.md` "Some settings have no admin screen" | fixed in #471 (B358): a "Search engines" section on `/admin/config/site` sets `robots_txt_custom` and the `AI_CRAWLERS` toggles | closed | additive |
| BL-83 (plugin variables) | A plugin's variables have no admin screen, by the recorded decision against a generic variable editor. | `crates/kernel/tests/config_admin_coverage_test.rs:48` | fixed in #471 (B358): a plugin declares a setting under `[config.settings]` in its manifest (label, type, optional help, range and length) and gets a screen at `/admin/plugins/{plugin}/settings` that renders and validates only what it declared; an undeclared `plugin.*` key is still the plugin's own state, with no screen, by the same decision this row recorded | closed | additive |
| BL-84 (freeze held by policy) | Under 0.x SemVer rules `cargo-semver-checks` cannot fail a contract break, so the freeze is held by review. It ends at the 1.0.0 tag with no work. | `.github/workflows/ci.yml:499`; `docs/design/Versioning.md` | open | post | n/a |

## From the AI assistant work

Four things the 0.102 assistant implementation ran into and nobody wrote down. None
is new; each is a row above, with what verifying it added.

| ID | Reported as | Row | What verification found |
|---|---|---|---|
| AI-1 | `save-item` bypasses `ItemService`, so a plugin write fires no taps | BL-25, BL-26 | True, deliberate, and undocumented at the WIT. The same path also skips cache invalidation (BL-26), which is the half a site's visitors see. It does enqueue embedding. |
| AI-2 | No `delete-item` binding in the SDK | BL-19 | Wider: the SDK binds none of the four `item-api` functions. |
| AI-3 | The admin form rejects loopback base URLs | BL-57 | True, with no allowance, while six other outbound AI paths never validate at all. One policy, broken in both directions. |
| AI-4 | `tap_item_view` output reaches the page JSON encoded | BL-35 | Fixed at `2ff3a62`: the kernel decodes view output before appending it. The report came from reading the macro, which still encodes. |

## Found while verifying

Three defects no source recorded, found while checking the ones they did.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-85 | One template that fails to parse empties the whole theme engine. Every root loads in a single call, a Tera parse error fails it, and startup substitutes an empty engine with a WARN, so every page, kernel pages included, is served as a 200 raw dump. This is what the trovato.rs site hit and reported as a missing comments template (BL-14). | `crates/kernel/src/state.rs:656-663`; `crates/kernel/src/theme/engine.rs:244-285` | fixed (B138): a template that does not parse stops startup naming its file and line; a deployment theme that does not parse is refused and the site keeps the stock theme | closed | additive |
| BL-86 | A plugin-served request body is capped at 256 KB, sized for "the tap I/O buffer", while the dispatcher refuses tap input over 64 KB. A body in between passes the 413 check and is answered 502 "Plugin handler failed". | `crates/kernel/src/routes/plugin_api.rs:88-92,380-386`; `crates/kernel/src/tap/dispatcher.rs:322-331` | open | 1.0.x | additive |
| BL-87 | `CRON_KEY` defaults to the constant `default-cron-key`, which `.env.example` also ships, and nothing warns when a site runs with it. `POST /cron/{key}` is public, so a site that never set the key lets anyone trigger cron (one run at a time, under the Redis lock), including plugin AI spend and index rebuilds. | `crates/kernel/src/config.rs:642`; `crates/kernel/src/routes/cron.rs:22,35-40`; `.env.example:32` | fixed (B376, this pull request): `CRON_KEY` has no default, and unset, empty or `default-cron-key` disables HTTP cron (403 for every key); a set key is compared in constant time and a refused attempt is logged without it; `.env.example` ships it empty | closed | additive |

## From Ritrovo

[Ritrovo](https://github.com/jeremyandrews/ritrovo) is the reference conference
site: five plugins, a bulk importer, an editorial pipeline and admin screens of
its own, run against the released `v0.102.0` image. Its `FRICTION.md` holds 34
entries, two carried from earlier work and the rest written on 2026-09-17 by a
host-in-the-loop test run and a status audit that set every promise in its design
brief against the running demo.

Ten of the 34 are findings this page already carried under another name. They are
not repeated as rows: each is named in the table below with the `BL-` number it
folds into, and where Ritrovo's evidence sharpens that row (a reproduction, a
file and line, a second half nobody had recorded) the sharpening is written into
the row itself.

Read against the source: `FRICTION.md` at Ritrovo `824a884` and
`docs/ritrovo/STATUS.md` at the same commit, which is `main` since pull request
#8 merged at 2026-09-17T16:46:41Z. Every status below is verified against this
tree at `980bf0a` with a file and line. A `FRICTION.md` claim the code did not
bear out is recorded as such in the row rather than dropped.

### The ten that were already here

| Ritrovo entry | Row | What Ritrovo added |
|---|---|---|
| `G-PERM-TAP-NOT-DISPATCHED` | BL-69 | A second consumer, and the count: `ritrovo_access` declares seven permissions, `ritrovo_importer` five, `ritrovo_notify` two, and no role can hold one. The workaround KNOWN-ISSUES.md gave (grant by SQL) is undone by BL-90. |
| `G-TRANSLATION-NO-WRITE-PATH` | BL-02 | The admin form and config import both write now; `item_translation` is an entity type in `ENTITY_TYPE_ORDER`, placed after `item` so a set ships both in one pass. What remains is the SDK: `save-item` takes opaque item JSON and the host behind it builds `UpdateItem`, which has no `language` field, and `CreateItem` with `language: None` hardcoded, so a plugin cannot set even an item's own language. A plugin can still reach the table through `db.insert` by declaring it in `db_tables`, which skips cache invalidation, search and revisions. |
| `G-ITEM-API-BYPASSES-ITEM-SERVICE` | BL-25 | `save-item` also could not set a stage or a language on create (both `None`), which is why a plugin cannot land content anywhere but Live. Language is accepted since #163; stage is recorded under BL-92, which is where that fix belongs. |
| `G-MAIL-UNAVAILABLE-IN-BACKGROUND` | BL-72 | Confirmed at `crates/kernel/src/tap/request_state.rs:188,208`: both background constructors set `email: None`. Every mail Ritrovo's brief sends is sent from cron or a queue worker, so this is the whole of its notification story, not a corner of it. Fixed by #180. |
| `G-PRESAVE-CANNOT-REFUSE` | BL-42 | The presave input is `{item_type, title, fields, status}` (`crates/kernel/src/content/item_service.rs:355-361`): no id, no stage, no author, so a tap cannot tell a create from an update. |
| `G-ADMIN-SCREENS-ARE-ADMIN-ONLY` | BL-41 | The comment moderation queue gates the same way (`crates/kernel/src/routes/admin.rs:524,529`), which BL-41 did not name. `trovato_comments` creates a `comment_moderator` role holding `administer comments` that cannot open the queue it exists for. |
| `G-QUEUE-WORKER-ERROR-IS-SUCCESS` | BL-50 | The SDK half: `crates/kernel/src/cron/mod.rs:228-231` treats any returned output as success, so a `#[plugin_tap]` worker returning `{"status":"error"}` has its job deleted with no retry and no dead letter. Only `#[plugin_tap_result]` can signal failure, and nothing in the signature says so. |
| `G-USER-API-NO-ADMIN-BYPASS` | BL-33 | Was re-confirmed at `crates/kernel/src/host/user.rs:49` against `crates/kernel/src/tap/request_state.rs:100-102`; closed by #96, which gave the kernel one notion of administrator. |
| `G-API-RATE-LIMITS-FIXED` | BL-01 | Two halves BL-01 did not carry: the limits are not per role (`crates/kernel/src/middleware/rate_limit.rs:99-120`, one `api` figure for everyone), and API tokens exist with no page to manage them, so a site cannot issue one through the interface. Both fixed in B69 Part 1: per-role counts through `RateLimitConfig::count_for`, and the token page at `/user/tokens`. |
| `G-NO-REQUEST-PROFILER` | BL-17 | Nothing under the old design name exists in this tree, which is worth recording because three design documents named it when this was written. Pull request #80 is open against BL-17. **Closed by BG14** (#264, #265 and the part 3 pull request): a request profile counts every statement, cache call, plugin call, render and outgoing call; telemetry spans cover each of them and export over OTLP; `performance_test` holds seven pages to exact counts. See [tracing.md](tracing.md) and [design/tracing-and-performance-tests.md](design/tracing-and-performance-tests.md). |

### The 24 that are new

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-88 (G-ITEM-INSERT-OUTPUT-DISCARDED) | `tap_item_insert` runs after the row exists and its output is bound to `_results` and never read, an `Err` included. `tap_item_update`, `tap_item_delete` and the revert dispatch do the same. Both plugin documents give the tap's return type as `Result<(), String>` and its purpose as pre-insert validation, which it cannot be in either half: it runs too late to prevent anything and nothing reads what it reports. The delete site even comments "can abort deletion". | `crates/kernel/src/content/item_service.rs:396-401,652-658,829-834,1505`; `docs/plugin-development.md:195,217`; `docs/plugin-quick-reference.md:60,74` | documents fixed (#163): both plugin documents now call insert, update and delete notifications whose output is ignored and name presave as the tap that changes a write; the code is unchanged | 1.0.x, **Ritrovo gate** | frozen; the contract says one thing and the code does another, so one of them changes |
| BL-89 (G-PLUGIN-INSTALL-WARNS-ON-AN-OVERLAY) | `trovato plugin install` derives a workspace root two directories above the plugin it found and warns when there is no build output there, without first looking at whether the module is already in place. For a plugin on an appended `PLUGINS_DIR` search path, which is how every external plugin is installed, that directory is the overlay's parent and has no `target/`, so the warning prints on every install and tells the operator to build something already built. | `crates/kernel/src/plugin/cli.rs:386-412` (`wasm_src.exists()` with no test of `wasm_dest`) | open | 1.0.x | additive |
| BL-90 (G-PERM-GRID-SAVE-REVOKES-PLUGIN-GRANTS) | Saving the permission grid revoked every plugin permission from every role: the handler built each role's desired set by filtering `KERNEL_PERMISSIONS` against the submitted checkboxes, and the save had replace semantics, so a permission the grid never rendered looked deliberately unchecked. The form now states which permissions it rendered and `set_permissions_within` confines removals to that set, so a permission the grid did not show keeps whatever it had. The checkbox key is an index rather than the name with spaces replaced by underscores, which was not reversible once plugin names brought underscores in. | `crates/kernel/src/models/role.rs` (`set_permissions_within`); `crates/kernel/src/routes/admin_user.rs`; `templates/admin/permissions.html` | fixed (#93) | closed | n/a |
| BL-91 (G-REVISION-HISTORY-500) | The revision history page and revert failed for any item that had a revision. `ItemRevision` carries `change_summary` and `ai_generated` beyond the eight columns `get_revisions` and `get_revision` selected. Both have `#[serde(default)]`, which does nothing for `sqlx::FromRow`, and neither has `#[sqlx(default)]`, so decoding a row failed on a missing column. Both queries now select all ten columns, and `the_revision_list_is_held_to_view_then_edit` loads the history of an edited item. | `crates/kernel/src/models/item.rs` (`get_revisions`, `get_revision`) | fixed `c137f2b` | closed | n/a |
| BL-92 (G-NO-ITEM-STAGE-TRANSITION) | Nothing moves one item from one stage to another. The item forms carry no stage and creation passes `stage_id: None`; the bulk actions are `publish`, `unpublish` and `delete`, which set `status`; `save-item` has no stage on create or update; `StageService::publish` moves a whole stage and no route calls it (`state.stage()` has no caller outside `state.rs`). The tutorial ships `variable.workflow.editorial.yml` describing the transitions and their permissions, and the kernel says in its own source that nothing reads it. Fixed in B69 Part 2: `UpdateItem::stage_id`, one rule in `ItemService` (`may_move`: edit access plus a transition naming exactly the pair whose permission the user holds; administrators exempt; no workflow, administrators only), selectors on both edit forms, a `move_to_stage` bulk action, `save-item`'s `stage`, and a `config import` check of the workflow. See `docs/design/stage-workflow.md`. | `crates/kernel/src/routes/item.rs:957`; `crates/kernel/src/routes/admin_content.rs:293,625-626`; `crates/kernel/src/host/item.rs:213`; `crates/kernel/src/stage/mod.rs:358-363`; `crates/kernel/src/routes/admin_stage.rs:14-19` | fixed (B69 Part 2) | 1.0, **Ritrovo gate** | additive for the route, the form field and the bulk action; frozen for the `save-item` half (an existing host call starts honouring a field it ignores) |
| BL-93 (G-DEFAULT-STAGE-IGNORED-ON-CREATE) | `/admin/structure/stages` tells the administrator that exactly one stage is the default, "which is where new content lands", and stores `is_default` on `stage_config`. Nothing reads it: creation binds `input.stage_id.unwrap_or(LIVE_STAGE_ID)`, and a search of the item service, the item routes, the content admin routes and the item model finds no reader. Marking a stage default changes nothing. Fixed in B69 Part 2: `Item::create` resolves a missing stage to the default in its INSERT (`COALESCE`), Live when none is marked. | `crates/kernel/src/models/stage.rs:107-108,290-297` (stored); `crates/kernel/src/models/item.rs:262` (ignored) | fixed (B69 Part 2) | 1.0, **Ritrovo gate** | frozen; what a create with no stage does is observable to every plugin that calls `save-item` |
| BL-94 (G-MAIL-CANNOT-REACH-A-USER) | A plugin has no way to send mail to one of the site's own users. `mail` has one function and the recipient is always the site's configured contact address, and `user-api` exposes no address either. The refusal to be a relay is right and it also rules out every message a site sends to its own members on a plugin's behalf. | `crates/wit/kernel.wit:212-225`; `crates/kernel/src/host/mail.rs:1-14`; `crates/wit/kernel.wit:55-58` | fixed (#182): `mail.send-to-user` behind the new `mail_users` capability; the kernel resolves the address, every message carries a one-click unsubscribe, and members resubscribe from their profile | post, **Ritrovo gate** | additive (a new `send-to-user(user-id, subject, body)` where the kernel resolves the address) |
| BL-95 (G-FORM-TAPS-UNREACHABLE) | `tap_form_alter`, `tap_form_validate` and `tap_form_submit` are declared, dispatched by `FormService`, and `FormService` is called by no route: it is constructed on `AppState` and `state.forms()` has no caller. The item forms are built by `FormBuilder` directly and the profile form is hand written. `form_state_cache` exists and its only writer is the content-type field screen, so there is no multi-step flow. The kernel records all of this in its own source. Subsumes the second sentence of BL-42, which named one tap and one route. Fixed in B71 Part 3: the item forms (`/item/add`, `/item/{id}/edit`), the admin content form and the profile form are built by `FormBuilder` as a `Form` and go through `FormService::build` (chained `tap_form_alter`, form state) and `process` (CSRF, `tap_form_validate`); `tap_form_submit` fires once after a save. | `crates/kernel/src/routes/plugin_api.rs:14-18`; `crates/kernel/src/form/service.rs:41-161`; `crates/kernel/src/state.rs:667,1177`; `crates/kernel/src/routes/item.rs:884,1090`; `crates/kernel/src/routes/auth.rs:1092-1101`; `crates/kernel/src/routes/admin_content_type.rs:366-368` | fixed (B71 Part 3) | closed | additive, on the BL-69 precedent: a declared tap that has never fired has no observable behaviour to change |
| BL-96 (G-QUEUE-NO-CROSS-PLUGIN) | A queue belongs to the plugin that pushes into it, so two plugins cannot share one. The queue host inserts every job under the caller's own plugin name, and the drain hands a claimed job to that plugin's `tap_queue_worker`; the queue name is a free label inside that namespace. `tap_queue_info` is read for one key, `concurrency`, from a JSON array, so `max_retries` and `retry_delay_seconds` are parsed by nothing. | `crates/kernel/src/host/queue.rs:124-127`; `crates/kernel/src/cron/mod.rs:179-193,224-231` | fixed by B81a (`push-to`, `shared_with`) | post, **Ritrovo gate** | additive as a declared shared queue with the worker resolved by the declaring plugin; frozen if `queue-push` changes meaning |
| BL-97 (G-NO-REQUEST-LANGUAGE) | A plugin could not tell which language the page was being rendered in. No host call returned the negotiated language, `ApiRequest` carried none, request-context keys are the plugin's own, and variables are namespaced per plugin (BL-03) so the site's language set was unreadable too. `tap_item_view` was dispatched inside `load_for_view`, which the item route called before it applied the translation overlay, so a view tap saw the untranslated item as well. | `crates/plugin-sdk/src/types.rs:784-812`; `crates/kernel/src/host/request_context.rs`; `crates/kernel/src/host/variables.rs:4-5`; `crates/kernel/src/content/item_service.rs:575-583` against `crates/kernel/src/routes/item.rs:353-356` | fixed by B525: `ApiRequest::language`, the `request-context` `language` host call, and the translation put over the item inside `load_for_view`, before the field filter and `tap_item_view` | closed | additive |
| BL-98 (G-LOCALE-STRINGS-NEVER-LOADED) | UI strings for any language but the default are never loaded, and nothing imports a `.po` file. `trovato_locale` preloads the default language and there is no other `load_language` call; `LocaleService::import_translations` has no caller anywhere in the tree: no route, no CLI command, no config entity. The tutorial ships `docs/tutorial/config/locale/it.po` and nothing reads it. A site configured in two languages serves the second one entirely in the first one's strings. The plugin that is supposed to do this cannot: `trovato_locale` is 47 lines describing itself as ".po file import support", it implements `tap_menu` and `tap_perm` only, it declares no host interfaces at all, and its two menu entries carry a `callback` with no `tap_api` behind it, so `/admin/config/locale` and `/admin/config/locale/import` are a startup warning (BL-13) and a 404. The same shape as `trovato_content_translation` in BL-02. | `crates/kernel/src/state.rs:645` (default only); `crates/kernel/src/services/locale.rs:74` (no caller); `plugins/trovato_locale/src/lib.rs:16-27`; `plugins/trovato_locale/trovato_locale.info.toml:8-11,25` | closed (B86b): `trovato locale import --language <lang> <file.po>` imports a `.po` file, and every request loads its negotiated language's strings (`middleware::language`), which its front-end and admin renders translate into, falling back to the default language. The plugin's two dead menu entries remain | 1.0, **Ritrovo gate** | additive |
| BL-99 (G-TILE-GATHER-QUERY-RENDERS-NOTHING) | `gather_query` and `menu` tiles render an empty placeholder that nothing fills: `<div class="tile-gather" data-query-id="…">` and `<nav class="tile-menu" data-menu="…">`, with no server-side rendering and no script in `static/` or `templates/` that reads either class. The tile type match is closed, so a plugin cannot supply one. Two of the five tile types an administrator can place do nothing. Both now render on the server: a `menu` tile through `elements/tile--menu.html` (#185), a `gather_query` tile through `elements/tile--gather_query.html`, running its gather as the viewer (#186). | `crates/kernel/src/services/tile.rs:78-126` (the closed match), `:98-107` and `:109-118` (the two empty placeholders); no consumer of `tile-gather` or `tile-menu` outside that file and its tests | fixed (#185 menu tiles, #186 gather tiles) | 1.0, **Ritrovo gate** | additive |
| BL-100 (G-SEARCH-PAGE-BLANK-WITHOUT-INDEX) | `/search` throws away the results the server rendered whenever the Pagefind index is absent, which on a stock install is always: `trovato_search` is disabled by default, so nothing builds one. The mechanism is sharper than the report had it. `search-init.js` hides `#search-fallback`, which holds the server-rendered results, and calls `Scolta.init` as soon as the `Scolta` symbol exists; `Scolta.init` then overwrites its own container with an empty search UI. Neither step waits on Pagefind, and the `import` of `pagefind.js` that fails is never checked. The server-rendered results are still in the HTML, which is what a `curl`-based check sees, so a smoke test passes for a page no visitor can use. | `static/js/search-init.js:20-26`; `static/js/scolta.js:1146,1153-1180` (container overwritten), `:196-198` (unchecked import); `templates/search.html:10,56` | fixed in #252 (B160), held in a browser by `tests/admin-a11y/specs/search-fallback.spec.mjs` (B377) | closed | n/a |
| BL-101 (G-USER-PROFILE-NOT-EXTENSIBLE) | A profile is a username, an email, a timezone and a password, and nothing can add to it. There is no display name, bio, avatar or notification preference, no public profile route, and `users.data` is exposed by no form. The form does not go through `FormService` (BL-95), so a plugin cannot alter it, and a plugin page cannot take an avatar because a plugin route's body is UTF-8 text (BL-107). | `crates/kernel/src/routes/auth.rs:1092-1101`; `templates/user/profile.html:37-59` | open | post, **Ritrovo gate** | additive |
| BL-102 (G-BATCH-NO-EXECUTOR) | A batch can be created, polled, cancelled and deleted, and nothing ever runs one. `update_progress`, `complete` and `fail` are called from nowhere outside `crates/kernel/src/batch/`, and `operation_type` is a free string with no implementation behind any value. `/api/batch` is a published endpoint that records intentions. | `crates/kernel/src/routes/batch.rs:88-114`; `crates/kernel/src/batch/service.rs:99,122,142` (no external caller) | fixed by B81b (`BulkActionRegistry`, `BatchExecutor`, the `__kernel_batch` queue arm) | 1.0.x, **Ritrovo gate** | additive |
| BL-103 (G-AJAX-ADMIN-ONLY-NO-CONDITIONAL-FIELDS) | `POST /system/ajax` requires the administrator flag and runs with `RequestState::without_services`, so a `tap_form_ajax` handler has no database, and it is closed a third time by a `form_state_cache` lookup nothing writes. There is no conditional field mechanism in the form types at all. Fixed in B71 Part 4: `/system/ajax` checks the CSRF header (a rotating per form token), that the form state was built for the caller and that they may still open the form, and dispatches with the services; 'Add another' is built by the server for any editor; `settings.visible_when` on a field definition hides it, drops its posted value and skips `required` while false. | `crates/kernel/src/routes/admin.rs:386-418`; `crates/kernel/src/routes/plugin_api.rs:16-18` (the kernel's own account) | fixed (B71 Part 4) | closed | additive |
| BL-104 (G-TUTORIAL-CONFIG-SET-DEFECTS) | The tutorial config set ships in the image (`Dockerfile:72`) and has four defects. (1) The main menu's "Call for Papers" link is `/open-cfps` where the gather's canonical URL and alias are `/cfps`, so the link in the shipped menu is a 404. (2) The three Italian aliases are stored with the prefix and `language: it`; the language middleware rewrites the URI before the alias middleware looks the path up, so those rows can only ever match a doubled prefix. (3) `item_type.conference.yml` declares no `field_topics`, which the tutorial's own importer writes and its gathers filter on, so one save through the edit form drops it. (4) `variable.workflow.editorial.yml` was read by nothing (BL-92, fixed in B69 Part 2, which also changed its publish transitions to the kernel's `publish content` so it imports before Part 5's plugin), and `locale/it.po` is imported by nothing (BL-98). | `docs/tutorial/config/menu_link.0193a5a0-0004-7000-8000-000000000003.yml:4` against `gather_query.ritrovo.open_cfps.yml:27`; `url_alias.f1a2b3c4-…yml:4-5` (and two siblings) against `crates/kernel/src/middleware/language.rs:7,158-161` and `crates/kernel/src/middleware/path_alias.rs:66-93`; `item_type.conference.yml` (no `field_topics`) | closed (A16): the kernel deleted `docs/tutorial/config/` and the image no longer ships it; Ritrovo's `demo/config/` is the one copy, and the tutorial imports it from a Ritrovo checkout | 1.0, **Ritrovo gate** | n/a (configuration and documentation) |
| BL-105 (G-NO-USER-DIRECTORY) | A plugin cannot look up a user it is not currently serving: `user-api` answers only about the caller's own request. The escape hatch is declaring the kernel's `users` table in `db_tables`, which no policy refuses and which hands the plugin every column. That second half is recorded on BL-28, whose allowlist it is, and belongs in the scope of the security review (BL-66). | `crates/kernel/src/host/user.rs:12-56`; `crates/wit/kernel.wit:55-58`; `crates/kernel/src/plugin/db_policy.rs:147-174` | fixed (#181): `user-api.load-users` answers id, name, status, timezone, language and created for up to 100 ids, behind the new `user_directory` capability; never an address | post, **Ritrovo gate** | additive (a lookup by id returning public profile fields) |
| BL-106 (G-VIEW-TAP-INPUT-CARRIES-NO-VIEWER) | The plugin documentation describes `tap_item_view(input: ItemViewInput) -> RenderElement`, and there is no `ItemViewInput` in the SDK: the kernel serialises the `Item` alone and the SDK tap returns a `String`. The viewer is reachable anyway, because the tap runs with the viewer's request state, and hiding a field is not a view tap's job: `tap_field_access` carries the viewer and removes fields before any view tap runs. A documentation defect that sent a real plugin to wait for a kernel change nobody needs. | `crates/kernel/src/content/item_service.rs:573,575-583`; `docs/plugin-development.md:215,292` | open | 1.0.x | additive (documentation) |
| BL-107 (G-FILE-NO-HOST-API) | A plugin cannot accept or store a file. There is no file interface among the WIT world's twelve imports, and a plugin route's body is UTF-8 text capped at 256 KiB, so a multipart upload to a plugin page is refused before the plugin sees it. | `crates/wit/kernel.wit:258-270` (the import list); `crates/kernel/src/routes/plugin_api.rs:92,309-313` | open | post, **Ritrovo gate** | additive if the body gains a field or a host call is added; frozen if `ApiRequest::body` changes type |
| BL-108 (G-PLUGIN-ROUTE-NO-HEADERS) | A plugin route sees no request headers and sets none. `ApiRequest` carries callback, method, path, params, query, body, user and a CSRF token; `ApiResponse` sets status, body, content type, theme and title. So a plugin cannot redirect after a POST, set `Cache-Control`, or read `Accept-Language`. | `crates/plugin-sdk/src/types.rs:784-812,884-918`; `crates/kernel/src/routes/plugin_api.rs:408-421` | open | post | additive (new optional fields on both records) |
| BL-109 (G-S3-STORAGE-REMOVED) | There is no S3-compatible storage backend. This is a recorded decision, not an omission: it was an unused, non-default optional feature and the last carrier of the legacy AWS-SDK TLS chain, and the source says so and names the way back. Listed so the documents that promise S3 stop being read as describing something outstanding. | `crates/kernel/src/file/storage.rs:1-8` | decided | closed, **Ritrovo gate** | n/a |
| BL-110 (G-REVISION-NO-COMPARE) | No route or template compared two revisions. `GET /item/{id}/revisions/compare?from=&to=` now does, field by field, computed from the two revisions' `fields` snapshots (`item_revision.change_summary` is never written, so there was nothing to read), with a preview of any revision beside it, both held to `view` then `edit` and filtered by field view access. | `crates/kernel/src/content/revision_compare.rs`; `crates/kernel/src/routes/item.rs` (`compare_revisions`, `preview_revision`) | fixed #169 | closed | n/a |
| BL-111 (G-SEARCH-NO-ADMIN-OR-ANALYTICS) | Search ranking is a JSON block in a template rather than configuration, there is no search settings screen, and nothing records a query: a search of `crates/kernel/src` and `templates/` finds no query log, no top-query report and no expansion hit rate. Per-type field weights, which do have a screen, are a different thing. | `templates/search.html:100-121`; no `admin/config/search` route in `crates/kernel/src/routes/mod.rs` | fixed: the settings model, the screen at `/admin/config/search`, ranking read from it by both backends, and the AI stage switches enforced on the server (#187); query analytics, the beacon, retention and the report at `/admin/reports/search` (#188); follow-up sentiment, classified off the request path (#189) | post, **Ritrovo gate** | additive |

### What the code did not bear out

Nothing in `FRICTION.md` was contradicted outright. Three entries are narrower or
wider than their text, and the rows above carry the corrected version:

- `G-SEARCH-PAGE-BLANK-WITHOUT-INDEX` blames the search template for loading
  `scolta.js`. The template is not the mechanism: `static/js/search-init.js:20-26`
  hides the server results and starts Scolta on the mere presence of the symbol,
  before any Pagefind load is attempted, and `Scolta.init` overwrites its
  container unconditionally. The finding is real and the fix is in the two scripts
  rather than the template (BL-100).
- `G-PLUGIN-INSTALL-WARNS-ON-AN-OVERLAY` describes the derived path. The
  reportable defect is narrower: the code never asks whether the module is already
  at its destination before warning that it is missing (BL-89).
- `G-REVISION-HISTORY-500` says neither extra field carries `#[sqlx(default)]`.
  Both carry `#[serde(default)]`, which reads as a default at a glance and does
  nothing for `sqlx::FromRow`. That is why the defect survived review (BL-91).

`G-S3-STORAGE-REMOVED` is not a defect in either direction: it is a decision the
kernel recorded, and it is listed as closed (BL-109) rather than open.

### Every blocked Ritrovo row, mapped

`docs/ritrovo/STATUS.md` sets all 107 promises in Ritrovo's design brief against
the running demo. Forty-eight carry the status "blocked on the kernel", meaning
they cannot be built on the released image without a kludge. Each row below names
the one identifier whose closure is what lets the row be built: close it and the
Ritrovo prompt that owns the row can do its half.

Where a row has more than one blocker the others are named as well, because the
row is not unblocked until all of them close. The primary is the one the row waits
on longest or the one the others depend on, and it is what the
[unblock order](#ritrovo-unblock-order) schedules.

All 48 map. None maps to nothing, so this pass found no gap in `FRICTION.md`:
every capability a blocked row names is a finding that was already written down,
either here or in Ritrovo's log.

Row ids are Ritrovo's: BMAD story numbers (29.1 to 39.7), `E4.x` for Epic 4's
unnumbered stories, `D1` to `D25` for the brief's "What It Demonstrates" table,
and `P1` to `P19` for its intended plugin taps.

| Ritrovo row | What it needs | Closes it | Also waits on | Ritrovo step |
|---|---|---|---|---|
| 30.3 | Configurable client-side ranking signals | BL-111 | | A9 |
| 30.6 | Sentiment analysis on search | BL-111 | | A9 |
| 30.7 | Search settings screen and query analytics | BL-111 | | A9 |
| 31.6 | AI Assist buttons injected into forms | BL-95 | | A9 |
| 34.4 | Slots, tiles, navigation and breadcrumbs | BL-99 | BL-104 | A9 |
| 35.2 | Role permissions with plugin Grant and Deny | BL-69 | BL-90 | A5 |
| 35.3 | Incoming, Curated, Live with enforced transitions | BL-92 | BL-93 | A5 |
| 35.4 | Revision history with revert, five scenarios | BL-91 | BL-110 | A5 |
| 36.1 | Form API pipeline with `tap_form_alter` | BL-95 | | A6 |
| 36.3 | Conditional CFP fields | BL-103 | | A6 |
| 36.4 | Three-step submission form landing in Incoming | BL-95 | BL-107, BL-92, BL-93 | A6 |
| 36.5 | `ritrovo_cfp` date validation and closing events | BL-42 | BL-96, BL-25 | A6 |
| 36.6 | `ritrovo_access` stage gating and field access | BL-69 | | A5 |
| 36.7 | Profile form with bio, avatar, preferences | BL-101 | BL-95 | A6 |
| 37.2 | Comment moderation queue for editors | BL-41 | | A7 |
| 37.4 | `ritrovo_notify` notifications and digests | BL-94 | BL-72, BL-105, BL-25 | A7 |
| 37.5 | Plugin to plugin through a shared queue | BL-96 | | A7 |
| 37.6 | Comment notifications to subscribers | BL-94 | BL-72 | A7 |
| 38.1 | Multilingual content model | BL-02 | | A8 |
| 38.2 | Language routing, switcher, interface strings | BL-98 | BL-104 | A8 |
| 38.3 | `ritrovo_translate` detection, queue, side by side | BL-02 | BL-88 | A8 |
| 38.4 | Italian conferences with English translations | BL-02 | | A8 |
| 38.5 | REST endpoints, including the write half | BL-25 | | A8 |
| 39.2 | Batch operations with progress | BL-102 | BL-92, BL-41 | A5 |
| 39.3 | S3-compatible storage | BL-109 | | A4 |
| D3 | Stages and revisions end to end | BL-92 | BL-91 | A5 |
| D6 | Form API: edit, multi-step, profile, subscription | BL-95 | BL-101 | A6 |
| D8 | Five plugins demonstrating the full tap lifecycle | BL-69 | BL-25, BL-94, BL-95, BL-96 | A7 |
| D9 | Plugin to plugin through the notifications queue | BL-96 | | A7 |
| D10 | Cron: daily import, digest emails, cleanup | BL-94 | BL-72 | A7 |
| D12 | Tiles: CFPs, this month, topic cloud, subscriptions | BL-99 | | A9 |
| D15 | Users and auth: profiles with bio and avatar | BL-101 | | A6 |
| D16 | Permissions: five roles, Grant and Deny, stage scope | BL-69 | BL-90 | A5 |
| D19 | REST API with keys and rate limits | BL-25 | BL-01 | A8 |
| D20 | Revisions: log, preview, revert to N, compare | BL-91 | BL-110 | A5 |
| D21 | i18n: translated content, interface strings, switcher | BL-02 | BL-98 | A8 |
| D22 | Multi-step submission with state in PostgreSQL | BL-95 | | A6 |
| D23 | AJAX: conditional fields, toggle, filters | BL-103 | | A6 |
| D25 | Batch: bulk publish Curated to Live, progress | BL-102 | BL-92, BL-41 | A5 |
| P6 | `ritrovo_cfp` validate dates, emit `cfp_closing_soon` | BL-42 | BL-88, BL-96, BL-25 | A6 |
| P9 | `ritrovo_notify` queue a notification on change | BL-25 | | A7 |
| P11 | `ritrovo_notify` worker sends mail or queues a digest | BL-94 | BL-72 | A7 |
| P12 | `ritrovo_notify` cron digest email | BL-94 | BL-72 | A7 |
| P13 | `ritrovo_translate` detect language, flag for translation | BL-88 | BL-25 | A8 |
| P15 | `ritrovo_translate` cron processes the translation queue | BL-02 | | A8 |
| P16 | `ritrovo_translate` language selector on the edit form | BL-95 | | A8 |
| P17 | `ritrovo_access` Grant, Deny, Neutral by role and stage | BL-69 | | A5 |
| P18 | `ritrovo_access` declares the editorial permissions | BL-69 | | A5 |

Seventeen of the 48 map to an identifier this page already carried (BL-02, BL-25,
BL-41, BL-42, BL-69) and 31 to one of the new rows. Counted by identifier, the
weight is where Ritrovo's own audit put it: BL-69 with BL-90 carries six rows,
BL-95 six, BL-94 five, BL-02 five, BL-25 three.

### Seven findings a blocked row names in passing

These carry the gate mark although no row's primary, because a row above does not
close until they close too: **BL-72** (37.4, D10, P11 and P12 send their mail from
cron or a queue worker), **BL-90** (35.2 and D16 lose by the grid what SQL
granted), **BL-93** (35.3 and 36.4 need new content to land where the operator
said), **BL-104** (34.4's menu links and 38.2's aliases), **BL-105** (37.4 must
resolve a subscriber), **BL-107** (36.4's logo upload), and **BL-110** (35.4 and
D20 want a comparison; closed with #169).

### Findings with no blocked row behind them

Six findings from Ritrovo's log block no row with the status "blocked on the
kernel", and so do not carry the mark. They are recorded because a Ritrovo step
still names them, and because two are 1.0 blockers on the day-one test in their own
right. Nothing here is a waiver: the mark follows the rule, and the rule is about
blocked rows.

| Finding | Why no mark | Where it still matters |
|---|---|---|
| BL-100 | E4.5, 34.5 and D14 are "kernel has it, Ritrovo does not use it" | A9 step 1 names it, and it is a 1.0 blocker on the day-one test |
| BL-97 | P14's row is "Ritrovo must build it" | A8 step 2 needs it for a language switcher that knows which language it is on |
| BL-108 | 37.3's row is "Ritrovo must build it" | A7 needs it for a subscribe toggle that works without JavaScript |
| BL-33 | P8 and P19 are "Ritrovo must build it" | A5 and A7, once either checks the viewer — closed by #96 |
| BL-50 | P3 is "Ritrovo must build it" | A4 makes the importer's worker a result type to work around it |
| BL-17 | D24 is "kernel has it, Ritrovo does not use it" | A9's cache walkthrough has nothing to profile with |

BL-89 and BL-106 block nothing at all; they are recorded for the operator and the
plugin author respectively.

## From the fix series

Four findings the A2 run turned up while landing the pull requests above, and did
not fix. Each names a location checked at `28a029b` or later.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-112 | The login page offers "Create one" linking to `/user/register`, unconditionally, and that route answers 404 whenever registration is closed. Closed is the default: with nothing stored, `RegistrationMode::resolve` returns `AdminOnly`, so a stock install shows every visitor a sign-up link that dead-ends. The template has no guard and no context variable to guard on. Next to BL-07: the same login page, the same class of defect, a link to a page that is not there. | `templates/user/login.html:57`; `crates/kernel/src/routes/auth.rs:467-471,490-492`; `crates/kernel/src/models/site_config.rs:79-97` (the default) | fixed (B376, this pull request): the login page gets `registration_open` and shows the sign up line only while registration is open; the failed verification page guards its "Register again" link the same way | closed | additive |
| BL-113 | The startup warning for a menu entry with a callback says the path "will 404". That is true of the callback and not of the path: a kernel route may serve it anyway, and two in-tree menu paths are served exactly that way, `/admin/content/media` and `/admin/content/comments`. So the warning tells an operator a working page is broken. Only the callback is dead. A wording fix, not a behaviour change. | `crates/kernel/src/routes/plugin_api.rs:126-129` (the message), `:97-117` (the rule, which is right) | open | 1.0.x | additive |
| BL-114 | `docs/design/Design-Web-Layer.md` describes the profiling middleware keeping a request-scoped `RequestProfile` and logging "detailed JSON traces for slow requests, including breakdown of DB query duration, WASM tap invocation duration, and template rendering duration", structured for Jaeger or Honeycomb. The middleware measures whole-request duration and nothing else: one `Server-Timing: total;dur=N` header and a log line over a threshold. There is no per-query, per-tap or per-template measurement anywhere, and no `RequestProfile` type. Doc drift, recorded next to BL-17, which is the same middleware. | `docs/design/Design-Web-Layer.md:13,41-70`; `crates/kernel/src/middleware/query_profiler.rs:47-80` | fixed (BG14): the profile, its per-statement, per-tap and render breakdown in the slow request line and `Server-Timing`, and OTLP export now exist as the document describes (`crates/kernel/src/telemetry/`) | closed | n/a (documentation) |
| BL-115 | Eleven plugin menu paths are served by no route, so every one of them is a navigation entry that 404s. Checked by composing the kernel's whole route set (218 paths; the kernel uses `.merge()` throughout and no `.nest()`, so every registered path is already absolute) and testing each menu path against it, including against every path-parameter route that might have swallowed one. None matched. (`trovato_audit_log`'s `/admin/reports/audit` has been served by a kernel route since B88b, `trovato_redirects`'s `/admin/config/redirects` since B164, `trovato_image_styles`'s `/admin/config/image-styles` since B478h, and `trovato_oauth2`'s `/admin/config/oauth` since B419g, and `trovato_media` lists `/media` no more since BG15f, which the kernel serves as the media library since BG15h, so six remain.) All eleven are declared with the SDK's `MenuDefinition`, which cannot carry `handler_type = "api"` and converts to `"page"`, so no plugin `api` route serves them either. Two groups: `/test-runs` and `/sites` (goose) and `/media` (`trovato_media`) look like pages that were never built; the other eight point at paths the kernel serves under different names, `/admin/categories` against the kernel's `/admin/structure/categories` being the clearest. Sibling of BL-13, and classed with it: the screens themselves are reachable, it is the menu that lies. | goose `plugins/goose/src/lib.rs:146,149`; `trovato_media/src/lib.rs:47`; `trovato_categories/src/lib.rs:21`; `trovato_locale/src/lib.rs:18,23`; `trovato_webhooks/src/lib.rs:19`; `trovato_oauth2/src/lib.rs:19`; `trovato_scheduled_publishing/src/lib.rs:23`; `trovato_image_styles/src/lib.rs:19`; `trovato_audit_log/src/lib.rs:18`; against `crates/plugin-sdk/src/types.rs:572-581,750-764` and `crates/kernel/src/routes/plugin_api.rs:149-151` | open | 1.0.x | additive (correct the paths, or build the pages) |
| BL-116 (G-ADMIN-DASHBOARD-NOT-DELEGABLE) | #92 gave every admin screen its own permission and left `/admin` itself on `administer site`, so a role granted only `administer comments` reached `/admin/content/comments` by typing the address and got 403 on the dashboard that would have linked to it. `docs/admin-permissions.md` recorded it as a known gap. `/admin` now takes `access administration pages`, the weakest permission in `KERNEL_PERMISSIONS`: admission to the section, no authority inside it. A migration grants it once to every role already holding `administer site`; nothing implies it afterwards. The dashboard's cards are filtered to what the viewer may open. The admin layout's sidebar is still unfiltered, which #92 introduced and this did not fix — see BL-117. | `crates/kernel/src/models/role.rs` (`KERNEL_PERMISSIONS`); `crates/kernel/src/routes/admin.rs` (`dashboard`); `crates/kernel/migrations/20260920000001_grant_access_administration_pages.sql`; `docs/admin-permissions.md` | fixed (#97) | closed | n/a |
| BL-117 (G-ADMIN-SIDEBAR-UNFILTERED) | The admin layout's sidebar (`templates/page--admin.html`) lists every administration screen unconditionally, so a delegated role sees a column of links that answer 403. Harmless but hollow: it has been so since #92 made those screens delegable, and #97 made it visible by letting a delegated role through the front door. Filtering it needs the viewer inside `render_admin_template`, which takes no session and has 80 call sites, so it is a signature change rather than a template edit. Fixed in B71 Part 6: `render_admin_template` takes the viewer, and the sidebar is built by `routes::admin_nav::sidebar` from one table of every screen and the permission its page asks for, so a viewer sees only the links they may open. | `templates/page--admin.html:177-209`; `crates/kernel/src/routes/helpers.rs:351` (`render_admin_template`, no session) | fixed (B71 Part 6) | closed | additive |

## From the tag1.com relaunch audit

Six kernel findings from the 2026-11-14 audit for the tag1.com relaunch, written
against v0.104.0 (`6177ba6`) and `main` at `7931030`. Its source is
`docs/RELAUNCH-PLAN.md` section 9 in tag1consulting/tag1-trovato, where they are
K1 to K6. Each was checked against `main` at `3c0c0d9` by reading the code, and
every line number below is at that revision. All six are still present; BL-121
reproduces only by measurement, and BL-122 is narrower than the audit described.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-118 (tag1 audit K1) | The kernel's WASI stubs provide `fd_write`, `random_get`, `environ_get`, `environ_sizes_get` and `proc_exit` from `wasi_snapshot_preview1`, and nothing else. A plugin built with current stable Rust (1.100) imports `clock_time_get`, which the same source built on 1.96 does not, and every tap it exports then fails at dispatch with `unknown import: wasi_snapshot_preview1::clock_time_get`. Loading does not catch it: the import pre-check skips WASI imports, the linker is built without instantiating, and the loader reports `loaded=N failed=0`, so the break first shows on the first request that dispatches to the plugin. The stock plugins escape it only because the image builds them on the pinned 1.96.0; bumping the pin would break all of them the same way. | `crates/kernel/src/plugin/runtime.rs:946-1032` (`add_wasi_stubs`), `:891-898` (the pre-check excludes WASI), `:707-711` (the load summary); `crates/kernel/src/tap/dispatcher.rs:437` (instantiation, per dispatch); `rust-toolchain.toml:27` (the pin) | fixed (#165): `clock_time_get` is provided for the realtime and monotonic clocks, and every import, WASI included, must resolve at load or the plugin fails to load naming it | 1.0 | additive |
| BL-119 (tag1 audit K2) | Two plugins may declare the same content type through `tap_item_info`, and neither is refused or warned about. Each declaration upserts the `item_type` row: label, description and fields are overwritten by whichever plugin is dispatched last, while `item_type.plugin` keeps the first, because the upsert does not update that column. The second plugin's `tap_perm` declarations for the type carry the same names as the first's and are dropped as duplicates, with a warning that names the permission and not the type collision behind it. Seen with `trovato_blog` and a site plugin both declaring `blog`. | `crates/kernel/src/content/type_registry.rs:186-234` (`sync_from_plugins`), `:237-266` (`register_type`, no ownership check); `crates/kernel/src/models/item_type.rs:143-169` (`upsert`, `plugin` not in `DO UPDATE SET`); `crates/kernel/src/plugin/permission_registry.rs:128-134` | open | 1.0.x | additive to warn; frozen if the second declaration is refused, since that changes what an existing `tap_item_info` answer does |
| BL-120 (tag1 audit K3) | The anonymous user's id is the nil UUID, and the kernel honours a `Grant` from a plugin's `tap_item_access` for any operation, writes included, whether or not the user is authenticated. Items written by config import carry the nil UUID as their author, so a plugin rule granting authors their own items treats every anonymous visitor as the author of every imported item. Measured on `7931030`, after #122 and #123: an anonymous `POST /item/<id>/edit` saved. The plugin's rule is the proximate fault, but the kernel is what turns the natural form of that rule into anonymous edit rights. Refusing a plugin grant of a write to an unauthenticated user, or no longer letting the anonymous id match an author, would close it whatever the plugin does. | `crates/kernel/src/models/user.rs:13`; `crates/kernel/src/content/item_service.rs:1276-1299` (grant aggregation, no authentication check), `:1308` (`is_own` compares the same ids); `crates/kernel/src/config_storage/direct.rs:916` (config-imported items get the nil author) | fixed (#469): a plugin's Grant of anything but `view` to a user who is not signed in counts as Neutral and is logged, and the "own" permissions need a signed in user (`crates/kernel/src/access/decide.rs`, `step_plugins` and `step_roles`); config imported items still carry the nil author (BL-135) | closed | frozen: a `tap_item_access` Grant of a write to an unauthenticated user no longer counts, documented in the WIT and the SDK |
| BL-121 (tag1 audit K4) | Gather queries inserted into `gather_query` after boot (by `config import` from the CLI, or a direct insert) are not served until the process restarts. Measured on `main` at `7931030`; v0.104.0 served them live, so this is a regression since the last release. The cause is not isolated. A background task re-reads the table every `CACHE_TTL_GATHER_QUERIES` seconds (default 60) and inserts every row into the query cache, and reading that path at `3c0c0d9` does not show why a new row would stay unserved; the gather changes since v0.104.0 are to validation (#118) and table rendering (#114), not to the reload. It needs a reproduction before a fix. | `crates/kernel/src/state.rs:1073-1085` (the reload task); `crates/kernel/src/gather/gather_service.rs:509-552` (`load_queries`), `:561-565` (`reload_from_db`); `crates/kernel/src/config.rs:10,43-45` (the interval) | fixed (#467): the definitions were reloaded, but the routes and feeds built from them were not; they are rebuilt after every reload now, so a row written after boot serves by its routes and feed within one reload (`tenant_isolation_test` `a_gather_row_inserted_after_boot_is_routed_by_the_next_reload`) | 1.0.x | additive |
| BL-122 (tag1 audit K5) | The release image ships the in-tree test and reference plugins as installable plugins. The Dockerfile builds WebAssembly only for the stock plugins, then makes a directory under `/app/plugins` for every directory in `plugins/` and copies in its `.info.toml` and migrations. So `test_ai_background`, `test_assistant_scope`, `test_e2e_callee`, `test_e2e_caller`, `test_e2e_nocaps`, `test_plugin_api`, `test_queue_worker`, `test_recovery_bystander`, `trovato_field_access_ref`, `trovato_record_ref` and `trovato_recovery_ref` are discovered with no module behind them; all are `default_enabled = false`, so none loads unless an operator enables it, and then it fails. `test_e2e_bystander` and `ritrovo_importer` have no `.info.toml`, so each becomes an empty directory that discovery warns about, and discovery runs twice per boot. The audit described this as shipping test plugins; at `3c0c0d9` it is their manifests and migrations that ship, not their code. | `Dockerfile:20-31` (the build list), `:55-68` (every `plugins/` directory copied); `crates/kernel/src/plugin/runtime.rs:612-614` (the warning); `crates/kernel/src/state.rs:362` and `crates/kernel/src/plugin/runtime.rs:651` (the two discovery passes) | partly fixed (A13b): the image assembles a plugin directory only for each module it built, and copies its `.info.toml`, `migrations/`, `components/`, `templates/` and `static/`, so no manifest ships without a module and no empty directory is warned about. The one reference plugin built on purpose is `trovato_field_access_ref` (B412): it ships disabled, and a site that enables it gets field level access rules from its `field_rules` variable without building a plugin, which the other reference and test plugins do not offer; `scripts/ci-check-image-contents.sh` fails CI if it leaves the image. Still open: discovery runs twice per boot | 1.0.x | additive (image build only) |
| BL-123 (tag1 audit K6) | On first boot the kernel dispatches `tap_install` to every enabled plugin that has not had it, and logs `tap_install not implemented or failed` at WARN for each one that returns nothing. No in-tree plugin declares `tap_install`, so a stock first boot logs one warning per enabled plugin, and a real install failure reads the same as a missing export. The dispatcher already tells the two apart: `dispatch_to_plugin_outcome` returns `NoHandler` for a plugin that does not implement the tap, and the boot code calls `dispatch_to_plugin`, which folds that into `None`. | `crates/kernel/src/state.rs:488-503`; `crates/kernel/src/tap/dispatcher.rs:146-175` | open | 1.0.x | additive |

## From Ritrovo's content model (B72)

Five gaps Ritrovo's conference content model ran into: a File field's file was
neither indexed nor kept, a config set could not ship a file, and category
references had no field kind, no rendering and no cardinality check. Each row is
marked in the pull request that fixes it.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-124 (G-CONFIG-IMPORT-NEVER-PROMOTES-A-FILE) | A File field stores the bare `file_managed` id, which the reference index did not read, and only the admin content form promoted a file out of `Temporary`. A file attached through `config import`, the item API or a plugin had no `file_reference` row (served to its uploader and admins only) and was deleted by the six hour temporary file cleanup. One seam, `content::file_refs`, now indexes File field ids and promotes every referenced file inside the item's write transaction on every write path, config import included, and a migration backfills stored items. | `crates/kernel/src/content/file_refs.rs`; `crates/kernel/src/content/item_service.rs` (`authorize_new_file_references`, `file_access`); `crates/kernel/src/config_storage/direct.rs` (`save_item`) | fixed (#176) | closed | additive |
| BL-125 (G-NO-FILE-CONFIG-ENTITY) | A config set could reference a file by id but not ship one: `ENTITY_TYPE_ORDER` had no file entity, and the only way to create a `file_managed` row was `POST /file/upload` with a session and CSRF header. `file.<uuid>.yml` with its bytes beside it under `path` is now a config entity, validated by the same `FileService::validate_file` an upload runs and stored `Permanent` under its declared id; export writes both back. | `crates/kernel/src/config_storage/yaml.rs` (`read_file_bytes`, `export_file_bytes`); `crates/kernel/src/config_storage/direct.rs` (`save_file`); `crates/kernel/src/file/service.rs` (`validate_file`, `store`) | fixed (#177) | closed | additive |
| BL-126 (G-PAGEFIND-IGNORES-FIELD-WEIGHTS) | The Pagefind export read only the field names from `search_field_config`, joined every value into one `data-pagefind-body` div in an order guessed from the names (`description`, `body`, `bio` first) and gave none a weight, so in the browser a match in a city ranked like a match in a summary. Each configured field is now its own element in the indexed region with `data-pagefind-weight` from its letter (A 10, B 4, C 2, D 1, the ratios of `ts_rank`'s defaults), ordered by weight then name, loaded once per build. | `crates/kernel/src/cron/pagefind.rs` (`searchable_fields`, `render_fragment`, `pagefind_weight`) | fixed (#187) | closed | additive |
| BL-127 (G-PAGEFIND-INDEX-OMITS-TITLES) | The export put the title in an `<h1>` outside `data-pagefind-body`, and Pagefind indexes only inside that region when a page has one, so a title alone was not findable in the browser. The title is now inside the region at weight A and keeps `data-pagefind-meta="title"`. | `crates/kernel/src/cron/pagefind.rs` (`render_fragment`) | fixed (#187) | closed | additive |

## From the trovato.rs site's raw SQL (B80)

The kernel's own reference site holds `raw_sql` for six statements that are
ordinary website work. Decision D-60 in
[plugin-query-surface.md](design/plugin-query-surface.md) is the answer; each
B80 part marks this row when it lands.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-128 (G-NO-PLUGIN-QUERY-SEAM) | A plugin cannot list content across types sorted and paged with each row's URL, build a sitemap, look an item up by alias, or read and write translations without `raw_sql`: Gather compiles all of it for a viewer but no host interface reaches it, `query-items` is one type with a fixed order and no stage, the structured `db` calls take equality maps only, and no host function writes `item_translation`. trovato.rs declares `raw_sql` for exactly these six statements. | `crates/wit/kernel.wit:366-380`; `crates/kernel/src/host/item.rs:449-529`; `crates/kernel/src/host/db.rs:320-530`; `plugins/trovato_site/src/lib.rs:250,475,727-750,779,886` in [trovato-site](https://github.com/jeremyandrews/trovato-site) | fixed (B80.5): `plugins/test_site_queries` does all six statements with no `raw_sql`, and every `raw_sql` holder is marked in the admin plugin listing, named at boot and explained in `docs/plugin-capabilities.md`; design D-60 (B80.1, #193); read seam `query.run` (B80.2); `query-items` reads the request's stage only (B80.2); Gather `filter_groups` and aggregates (B80.3); `db` array where, `upsert`, `insert-many` and `item-api` translation writes (B80.4) | 1.0.x | additive |

## From the Bottega needs check (BG1)

Bottega is a planned multi-author, multi-site host built on Trovato. Its needs
were checked against `main` at `754119b` on 2026-11-22; the full result, need by
need, is [docs/design/bottega-needs.md](design/bottega-needs.md). These are the
gaps no row above already covered. Each row names where the fix belongs under the
rule in [kernel-minimality-audit.md](kernel-minimality-audit.md): the kernel
enables, plugins implement. A row is classed 1.0 only when adding it after the tag
would break the frozen plugin contract or the stored data format; that is true of
one row, BL-129.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-129 (G-TENANT-CONTRACT-UNDECIDED) | The tenant layer is half built, and its contract is not written down. `tenant`, `user_tenant` and a `tenant_id` column on ten kernel tables exist, but `resolve_tenant` is never mounted, nothing reads `TenantContext`, `GatherQueryBuilder::with_tenant` has no caller, `site_config.key` is a primary key on its own and `url_alias` is unique on `(alias, language, stage_id)`, so two sites cannot hold the same setting or the same path. The WIT has no tenant at all: every host function (`query-items`, `query.run`, `db`, `user-has-permission`, `save-item`) answers for the whole install, and plugin-owned tables carry no `tenant_id`. Once 1.0 freezes that behaviour, making those functions tenant-scoped changes what an existing call returns. Before the tag, decide and document: whether host functions and gathers are scoped to the request's tenant (and how a network-wide listing opts out), whether vocabularies and users are shared across tenants, which uniqueness constraints gain `tenant_id`, and whether config export carries a tenant. Placement: kernel; tenancy is infrastructure every plugin depends on. | `crates/kernel/migrations/20260330000006_create_tenant.sql`, `20260330000007_add_tenant_id_to_tables.sql`, `20260330000008_create_user_tenant.sql`; `crates/kernel/src/middleware/tenant.rs` (`resolve_tenant`, `TenantResolution`); `crates/kernel/src/models/tenant.rs`; `crates/kernel/src/gather/query_builder.rs` (`with_tenant`); `crates/kernel/migrations/20260215000001_create_site_config.sql`; `crates/kernel/migrations/20260216000004_create_url_alias.sql`; `crates/wit/kernel.wit` | open | 1.0 | frozen (the decision and its documentation; the building is BL-130) |
| BL-130 (G-TENANCY-NOT-WIRED) | A second site cannot be served. `TenantResolution` knows only `Default` and `Header`; the subdomain and path-prefix strategies its module names fall back to the default; `tenant` has no host or domain column; `SITE_URL` is one value for the install, so feeds, sitemaps and mail links name one address; and caches key by tenant only in `CacheLayer`, not in the in-process caches. Needs host-based resolution with custom domains, a per-tenant site name and base URL, tenant-scoped reads and writes, and per-tenant cache keys, all as BL-129 decides. Placement: kernel. | `crates/kernel/src/middleware/tenant.rs`; `crates/kernel/src/config.rs` (`SITE_URL`); `crates/kernel/src/cache/mod.rs` (tenant key prefix); `crates/kernel/src/cache/generation.rs` | open | post | additive, once BL-129 is decided |
| BL-131 (G-NO-PER-SITE-THEME) | One default theme and one admin theme serve the whole install: `ThemeEngine::active` is a single `RwLock<ActiveThemes>` read from the `theme_default` and `theme_admin` settings. A theme cannot be chosen per site. Placement: kernel (theme selection is rendering infrastructure). | `crates/kernel/src/theme/engine.rs` (`current_theme_name`, `active`, `set_active`); `crates/kernel/src/theme/registry.rs` (`DEFAULT_THEME_KEY`) | open | post | additive |
| BL-132 (G-ROLES-ARE-INSTALL-WIDE) | Roles and grants apply to the whole install. `roles`, `user_roles` and `role_permissions` have no tenant column and `user_tenant` has no role, though its migration comment promises per-tenant roles. A site owner, author or moderator role for one site, and a comment moderation queue scoped to the sites a moderator holds, cannot be expressed; the queue at `/admin/content/comments` lists every comment. Placement: kernel (permission checks are kernel); the stock role names can ship in a plugin. | `crates/kernel/migrations/20260212000002_create_roles.sql`; `crates/kernel/migrations/20260330000008_create_user_tenant.sql`; `crates/kernel/src/routes/admin.rs` (`list_comments`) | open | post | additive, once BL-129 says how a permission check sees the tenant |
| BL-133 (G-NO-SITE-CREATION-AT-RUNTIME) | No route, screen, CLI command or service creates a tenant. Self-service account registration exists (`RegistrationMode`, off by default), but nothing lets a new account create a site. Placement: a tenant service and admin screen in the kernel; a self-service "start a site" flow in a plugin. | `crates/kernel/src/routes/` (no tenant route); `crates/kernel/src/models/site_config.rs` (`RegistrationMode`) | open | post | additive |
| BL-134 (G-ROUTERS-BUILT-ONCE) | Gather query definitions reload at runtime (`GatherService::reload_from_db`, the `CacheKind::Gather` signal), but the routers that serve a gather's `display.routes` and its feeds are built once in `main.rs`, so a gather or feed path added after boot 404s until every server restarts. Templates are read once too (BL-81). A site created at runtime needs both. Placement: kernel. | `crates/kernel/src/main.rs` (`build_gather_route_router`, `routes::feed::build_feed_router`); `crates/kernel/src/gather/gather_service.rs` (`reload_from_db`) | fixed (#467): gather routes, feeds, plugin API and owned vocabulary routes are `routes::live`, rebuilt on every gather write and reload and swapped in, per site in `host` mode; templates (BL-81) still read once | post | additive |
| BL-135 (G-NO-FAITHFUL-IMPORT) | There is no way to import an old site whole. Config import keeps an item's id, `created` and `changed` but writes the nil author (BL-120), and users and comments are not config entity types at all. The item routes, the plugin `save-item` call and the MCP `create_item` tool all assign a new id, the acting user and the current time. So the ports wrote SQL. Needs users and comments as importable entities, and an opt-in, permission-gated way for an import to keep id, author and dates. Placement: the seam in the kernel (config import and an opt-in on the item host call); any source-specific importer in a plugin. | `crates/kernel/src/config_storage/yaml.rs` (`ENTITY_TYPE_ORDER`); `crates/kernel/src/config_storage/direct.rs` (`save_item`); `crates/kernel/src/host/item.rs`; `crates/kernel/src/models/item.rs` (`create_with_file_refs`) | open | post | additive (an opt-in) |
| BL-136 (G-REVISIONS-NOT-REMOVABLE) | A revision cannot be removed. The revision routes list, compare, preview and revert only; the `item_revision_immutable` trigger blocks updates; a revision is deleted only when its item is; the `retention_days` columns are read only by the retention cron, which deletes expired items and past revisions (B385b), so there is still no revision delete operation for an editor. Placement: a revision delete and prune operation in the kernel (it owns the table and its trigger); a retention policy can be a plugin. | `crates/kernel/src/routes/item.rs` (revision routes); `crates/kernel/migrations/20260330000005_add_revision_ai_generated.sql` (`item_revision_immutable`), `20260819000001_allow_revision_author_anonymization.sql`; `crates/kernel/migrations/20260330000003_add_item_retention_days.sql` (`retention_days`) | open | post | additive |
| BL-137 (G-NO-AUTHOR-FOLLOW) | A reader cannot follow an author. `user_subscriptions` subscribes a user to one item and nothing calls `Subscription::`; what exists for authors is the per-author feed at `/blog/author/{user}/feed.xml`. Placement: plugin, using `mail.send-to-user` (BL-94) and the plugin queue. | `crates/kernel/src/models/subscription.rs`; `crates/kernel/migrations/20260315000001_create_user_subscriptions.sql`; `plugins/trovato_blog/migrations/002_author_and_tag_feeds.sql` | open | post | additive |
| BL-138 (G-SEARCH-MISSES-NON-TEXT-FIELDS) | Search covers the title, every text field, configured fields and published comments, but not tag or record references, numbers or dates, and a match inside a comment returns the item, not the comment. Placement: kernel (search is kernel infrastructure). | `crates/kernel/migrations/20261125000001_search_covers_text_fields_and_comments.sql` (`item_search_vector`); `crates/kernel/src/cron/pagefind.rs` | open | post | additive |
| BL-139 (G-NO-SIMILAR-ITEM-QUERY) | `FilterOperator::SemanticSimilarity` ranks by similarity to a text query; there is no "items like this item" mode, so related posts cannot be listed. The approximate index is BL-79. Placement: kernel (a gather operator beside the existing one). | `crates/kernel/src/gather/types.rs` (`SemanticSimilarity`); `crates/kernel/src/services/vector_store.rs` (`similarity_search`) | open | post | additive |
| BL-140 (G-NO-DATE-PART-FILTER-OR-RANDOM-SORT) | Gather cannot select items by month and day across years ("on this day") or sort at random ("a random archive item"): `FilterOperator` has no date-part operator, `ContextualValue` has no day-of-year value, and `SortDirection` is `Asc` or `Desc`. Both extension points exist (`FilterHandler`, `SortHandler`) with nothing registered. Placement: plugin, through those extension points. | `crates/kernel/src/gather/types.rs` (`FilterOperator`, `SortDirection`); `crates/kernel/src/gather/extension.rs` | open | post | additive |
| BL-141 (G-NO-PER-DOMAIN-COMMENT-LIMIT) | The `comment` rate bucket counts per IP or per user (four a minute by default, configurable per role). Nothing limits by email or URL domain, so many accounts on one domain are many buckets. Placement: kernel (rate limiting is middleware). | `crates/kernel/src/middleware/rate_limit.rs` (the `comment` bucket, `categorize_path`) | open | post | additive |
| BL-142 (G-SPAM-DEFENCE-OFF-BY-DEFAULT) | Nothing defends comments on a fresh install. `trovato_spam` and `trovato_captcha` are `default_enabled = false`; the spam plugin needs a configured AI provider; the captcha needs a Turnstile key and passes a request through when the token or key is missing; and the comment route takes a raw POST that never runs `tap_form_validate`, so the captcha cannot reach comments even when enabled. Placement: plugins for the defences; the kernel change is to run form validation taps on the comment route. | `plugins/trovato_spam/trovato_spam.info.toml`; `plugins/trovato_captcha/src/lib.rs`; `crates/kernel/src/routes/comment.rs` (`create_comment_inner`) | open | post | additive |
| BL-143 (G-BLOCKLIST-LOGIN-ONLY) | Access rules (username, email and host patterns) are checked at login and registration only; posting a comment never consults them, and there is no list of blocked link domains or words. Placement: kernel for the check on comment posting (it owns `access_rule`); content lists can be a plugin. | `crates/kernel/src/services/access_rule.rs` (`is_blocked`); `crates/kernel/src/routes/auth.rs`; `crates/kernel/src/routes/comment.rs` | open | post | additive |
| BL-144 (G-NO-INDIEAUTH) | No IndieAuth sign-in. `trovato_oauth2` is an authorization server for API clients, not a client; the only login methods are password and passkey. Placement: plugin, given a kernel seam that lets a plugin vouch for an identity and the kernel open the session. | `plugins/trovato_oauth2`; `crates/kernel/src/routes/oauth.rs`; `crates/kernel/src/services/webauthn.rs` | open | post | additive |
| BL-145 (G-NO-WEBMENTION) | No Webmention, sent or received. Placement: plugin, using the `http` host interface to fetch and check the source, and a plugin route to receive; it needs request headers (BL-108) and a way to create a comment from a plugin. | (absent: no match for `webmention` or `pingback` anywhere) | open | post | additive |
| BL-146 (G-NO-ACTIVITYPUB) | No ActivityPub: no WebFinger, actor, inbox, outbox or HTTP Signatures. Placement: plugin; it needs request headers on plugin routes (BL-108), routes added without restart for new sites (BL-134), and a way to create a comment from a plugin. | (absent: no match for `activitypub`, `webfinger` or `inbox`) | open | post | additive |
| BL-147 (G-NO-MICROFORMATS) | The stock templates carry no microformats2 classes (`h-entry`, `h-card`, `e-content`, `dt-published`). Placement: kernel (the stock templates are the kernel's). | `templates/` (no match for `h-entry` or `h-card`) | open | 1.0.x | additive |
| BL-148 (G-EXPORT-JSON-ONLY) | `/user/data-export` queues an archive of account data and uploads. The account document is JSON. There is no Markdown form, and plugin data is missing because `tap-user-export` is declared in the WIT but not dispatched. Placement: kernel. | `crates/kernel/src/routes/user_data_export.rs` (`export_my_data`); `crates/wit/kernel.wit` (`tap-user-export`) | open | post | additive |
| BL-149 (G-MAIL-NOT-QUEUED) | Mail is sent inline or on a spawned task and dropped on failure; the circuit breaker stops attempts but does not retry, and no table holds unsent mail. Verification and password reset mail are lost when SMTP fails. Placement: kernel; the plugin queue's backoff could carry it. Before the tag, the WIT should say that a successful `mail` call means accepted, not delivered, so a queue can follow additively. Fixed in BG18 ([mail-queue.md](design/mail-queue.md)): every message is a `mail_outbox` row written with the write that caused it, sent by workers with backoff and jitter, and ends sent, failed with its reason, suppressed or cancelled; one time secrets are minted at send time; the WIT says a successful call means accepted for delivery. | `crates/kernel/src/services/email.rs` (`EmailService`, `NewMail`); `crates/kernel/src/services/mail_worker.rs`; `crates/kernel/src/services/mail_transport.rs` | fixed (BG18) | closed | additive (with the documentation above) |
| BL-150 (G-NO-ABUSE-REPORTS) | There is no way to report an item or comment, and no record of notices and the action taken on them with timestamps and a statement of reasons, as the EU Digital Services Act asks of a host. `trovato_contact` is a general form that stores nothing. Placement: plugin (one plugin can own reports and their records). | `plugins/trovato_contact/src/lib.rs` | open | post | additive |
| BL-151 (G-MODERATION-NOT-AUDITED) | `AuditService::log` has no caller, so the `audit_log` table that `trovato_audit_log` creates and lists is always empty: approving or deleting a comment, unpublishing an item and blocking a user write no audit row. `security_audit_log` records authentication events only. Placement: kernel. Fixed in B88b: every write service (item, comment, user, role, category, alias, menu link, tile, stage) records an `audit_log` row through `services::audit::AuditTrail` when the plugin is enabled, listed at `/admin/reports/audit`; role, permission grant, role membership and blocked-state changes, password login, and password resets by email and from the command line emit security events. | `crates/kernel/src/services/audit.rs` (`log`); `plugins/trovato_audit_log/migrations/001_create_audit_log.sql`; `crates/kernel/src/audit.rs` (`SecurityEventKind`) | fixed (B88b) | closed | additive |
| BL-152 (G-NO-UPLOAD-QUOTA) | The per file size limit is configurable (B381a): `UPLOAD_MAX_FILE_SIZE` sets the process ceiling (10 MiB unless set) and `/admin/config/media` sets lower limits site wide, per file type group and per role. Uploads are also limited by the `uploads` rate bucket, but not by a total per user: that half stays open until B381b. Placement: kernel (file service). | `crates/kernel/src/file/service.rs` (`FileService::upload_limit`); `crates/kernel/src/file/limits.rs`; `crates/kernel/src/middleware/rate_limit.rs` (`uploads`) | open | post | additive |
| BL-153 (G-NO-HTML-PAGE-CACHE) | Anonymous HTML pages carried no `Cache-Control`, `ETag` or `Last-Modified`, and there was no page cache, so every anonymous page view rendered. Feeds already answered with `ETag`, `304` and `public, max-age=300`. Fixed for the CDN half in B303: an anonymous, cookie-free, `GET`/`HEAD`, 200, HTML response whose language the URL alone decided may now carry `Cache-Control: public` (`EDGE_CACHE_MAX_AGE`/`EDGE_CACHE_S_MAXAGE`, off by default) and a tag header (`EDGE_CACHE_TAG_HEADER`) a write purges after it commits, through a purge plugin (`trovato_cdn_purge_http`, `trovato_cdn_purge_cloudflare`). The internal page cache followed in B313: `PAGE_CACHE_TTL` (off by default) keeps the same shareable pages in Redis, invalidated by tag versions the B303 drain applies (`crates/kernel/src/cache/page.rs`, `crates/kernel/src/middleware/page_cache.rs`); `ETag`/`304` handling was not part of it. Placement: kernel. | `crates/kernel/src/routes/feed.rs` (`ANONYMOUS_MAX_AGE_SECS`); `crates/kernel/src/cache/mod.rs` (`CacheLayer`, `invalidate_tag`); `crates/kernel/src/middleware/edge_cache.rs`, `crates/kernel/src/edge_cache/mod.rs` (the CDN half, B303) | done | post | additive |

## From the Rules architecture reversal (BG12)

[gap-analysis.md](alignment/gap-analysis.md) #11 and [roadmap.md](alignment/roadmap.md)
said the tap system plus webhooks cover the same ground as an actions/triggers
layer and skipped it. [rules.md](design/rules.md) reverses that for a hosted
network of site owners who cannot write a tap, and lays out the build in ten
parts, each ending at one merged pull request, in the dependency order the rows
below repeat. Every row is additive and `post` by this page's own test (a
capability, not a defect); none blocks 1.0. Sizes are the design doc's own
estimate, not a line count. These ten rows are new since the 2026-09-17
verification this page's [Tally](#tally) counts from and are not folded into it.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-154 (G-RULES-NO-EVENT-CATALOGUE) | No events/conditions/actions layer exists; automation is Rust taps a site owner on a hosted network cannot write. Part 1 (size: M): the kernel-only event catalogue and the `TapDispatcher` forward to a new `tap_rules_event`, with a test plugin proving the zero-listener path stays one `HashSet` lookup. Placement: kernel. Depends on nothing. | `docs/design/rules.md` sections 4, 13; `crates/kernel/src/tap/dispatcher.rs`; `crates/kernel/src/plugin/info_parser.rs`; `crates/wit/kernel.wit` | open | post | additive |
| BL-155 (G-RULES-NO-STORAGE) | Rules plugin skeleton: Part 2 (size: M): the `rule` config entity and its table, the per-site least-privilege service account and its role-grant screen, and bare list/enable/disable/delete with no builder yet. Placement: plugin (`trovato_rules`, new). Depends on BL-154. | `docs/design/rules.md` section 9, 13 | open | post | additive |
| BL-156 (G-RULES-NO-BUILDER) | No form-based when/if/then builder for the core condition and inline-safe action set. Part 3 (size: L): field comparisons (including `LinkCount`), role/type/stage/moderation conditions, and the inline-safe set-a-field/move-a-stage/deny-access actions, on the existing `FormService` pipeline. Placement: plugin. Depends on BL-155. | `docs/design/rules.md` sections 5, 6, 11 | open | post | additive |
| BL-157 (G-RULES-NO-QUEUE-ACTIONS) | No queued action execution, run log, idempotency or budgets. Part 4 (size: L): every non-inline-safe action (create-an-item, send-mail, publish/unpublish, hold-for-moderation, refresh-cache, and add/remove-a-role guarded by a single-site check until BL-132), the per-rule run log, the retry idempotency key, and the per-rule/per-site/network budgets. Placement: plugin, on the existing `plugin_queue`. Depends on BL-156. | `docs/design/rules.md` sections 6, 7, 10 | open | post | additive |
| BL-158 (G-RULES-NO-WEBHOOK-ACTION) | No outgoing-webhook action. Part 5 (size: M): HMAC signing and retry on the kernel's hardened `http` interface, a new `rules_webhook` rate bucket, and `crypto-api`-backed secret storage. Placement: plugin. Depends on BL-157. | `docs/design/rules.md` section 6 | open | post | additive |
| BL-159 (G-RULES-NO-GATHER-CONDITION) | No Gather-backed conditions (named count templates, or "item matches a saved view" as a fan-out for itemless events), recursion guard, or "start another rule set" action. Part 6 (size: M): both async-only Gather condition types, the `rules_depth` guard and cycle auto-disable. Placement: plugin. Depends on BL-157. | `docs/design/rules.md` sections 5, 7 | open | post | additive |
| BL-160 (G-RULES-NO-DRY-RUN) | No dry run or run-log viewer. Part 7 (size: S): the `describe`/`execute` split on every action, the dry-run picker, and the admin run-log screen. Placement: plugin. Depends on BL-157. | `docs/design/rules.md` section 10 | open | post | additive |
| BL-161 (G-RULES-NO-NETWORK-SCOPE) | No network-scoped rule category. Part 8 (size: M): `administer network rules`, the network sentinel tenant, and the builder's site-vs-network switch. Placement: plugin. Depends on BL-129/BL-130/BL-132 (the tenant contract) landing first, and on BL-155. | `docs/design/rules.md` section 8 | open | post | additive, once BL-129 is decided |
| BL-162 (G-RULES-NO-INBOUND-WEBHOOK) | No `webhook.received` event: no inbound webhook receiver exists anywhere in the kernel or in `plugins/trovato_webhooks` today. Part 9 (size: S, once the receiver exists): add the catalogue row and worked example 10. Placement: kernel/plugin seam first, then this row. Depends on an inbound webhook receiver being built (not this plan). | `docs/design/rules.md` sections 4, 14 | open | post | additive |
| BL-163 (G-RULES-NO-BILLING-EVENT) | No `billing.payment_succeeded` event: BG5 billing does not exist in any form. Part 10 (size: S, once BG5 exists): add the catalogue row and worked example 4. Placement: this row only; BG5 itself is separate work. Depends on BG5 existing. | `docs/design/rules.md` sections 4, 14 | open | post | additive |
| BL-172 (G-NO-CATEGORY-REFERENCE-FIELD-KIND) | `FieldType` had no category kind: `RecordReference` targets item types, so a field holding topics was declared as something else, no form rendered a tag widget, and only items had an autocomplete endpoint. `FieldType::CategoryReference(category_id)` stores an array of tag uuid strings (the shape gather's tag operators read); the field screens offer it with a required category select, the item form renders it as the reference widget pointed at `GET /api/v1/tags/autocomplete`, and every write refuses a value that is not a tag of the field's category. **API change**: an added SDK variant. | `crates/plugin-sdk/src/types.rs`; `crates/kernel/src/content/field_values.rs`; `crates/kernel/src/content/form.rs`; `crates/kernel/src/routes/api_v1.rs` (`autocomplete_tags`); `crates/kernel/src/content/type_registry.rs` (`add_field_in_category`) | fixed (#178) | closed | frozen (an added `FieldType` variant; additive on the wire, breaking for a plugin that matches `FieldType` exhaustively) |
| BL-173 (G-ITEM-ROUTE-DOES-NOT-RESOLVE-CATEGORY-TAGS) | The item route resolved `RecordReference` fields to `referenced_items` and nothing resolved a tag uuid, so a template could not show a topic's label or link it to its listing. `referenced_tags`, keyed by field name, gives each tag's label, slug, the URL of the gather route whose `tag_category` maps its category, and its ancestors root first, in one query for the tags and one recursive query for every ancestor. | `crates/kernel/src/content/item_service.rs` (`referenced_tags`); `crates/kernel/src/models/category.rs` (`Tag::find_by_ids`, `Tag::get_ancestors_of`); `crates/kernel/src/gather/gather_service.rs` (`tag_url`); `crates/kernel/src/routes/item.rs` | fixed (#178) | closed | additive |
| BL-174 (G-CARDINALITY-IS-INERT) | A field's `cardinality` was checked by the item form's submission builder only; the item API, plugin `save-item`, revert and `config import` stored any number of values. One check, `content::field_values::check_field_values`, runs in the item service on create, update and revert (so behind every route and `save-item`), in the form for the field error, and in config import's validation pass before anything is written. It judges written values only; stored data is not rewritten. | `crates/kernel/src/content/field_values.rs`; `crates/kernel/src/content/item_service.rs` (`checked_file_references`); `crates/kernel/src/config_storage/yaml.rs` (`validate_item_field_values`) | fixed (#178) | closed | frozen (`save-item` now refuses what it stored before, with the new `ERR_ITEM_INVALID_FIELDS`, -64) |

## The fix series against this page

Eleven of the twelve pull requests that were open against rows on this page have
merged, each as the squash commit its row now carries. Kept as the index of which
commit answers which row.

| Pull request | Row | Landed as |
|---|---|---|
| #70 Point the login page's Forgot password link at the recovery page | BL-07 | `a48a7ec` (the link only; the row stays open) |
| #71 Bump rustls to 0.23.45 for RUSTSEC-2026-0285 | advisory, no row | `7904e24` |
| #72 Move the login page's passkey script out of the inline block its CSP blocks | BL-08 | `73a9160` (login only; four templates remain) |
| #73 Serve .md, .txt and .xml static files with a type a browser displays | BL-09 | `c4dffc5`, completed by #90 |
| #74 Write the two content translation admin templates the routes render | BL-15 | `dcb7b35` |
| #75 Default the timestamps a hand-written config file omits | BL-11 | `279fef5` |
| #76 Import an item's promote and sticky, and update created on re-import | BL-10 | `d2dc666` |
| #77 Stop trovato_blog declaring a tap_item_view it never exported | BL-12 | `e0add82` |
| #78 Remove the menu callbacks the kernel never dispatches from 16 plugins | BL-13 | `54cf968` |
| #79 Render a themed plugin page's title as its heading | BL-16 | `c96858e` |
| #80 Apply the request timing middleware that was attached to no router | BL-17 | `28a029b` |
| #81 Read the field trovato_blog defines in the blog listing teaser | BL-21 | **open** |
| #90 Finish BL-09, read both body field names, and bring this page up to date | BL-09, BL-21 | this pull request |

#81 is the one that did not land. Rebasing it onto a `main` that already carried
#85 left its own test asserting an address the template no longer emits: #85 moved
the row URL out of the template's literal text and into a `row_url` variable,
which Tera HTML-escapes, so the `/item/{id}` the test looks for renders as
`&#x2F;item&#x2F;{id}`. The teaser fix itself works — the rendered page carries
the text — and the assertion is what is stale. BL-21 records the listing template
as still open until it lands.

#74 closed half of what Ritrovo row 38.3 waits on. The other half is BL-02, the
write path itself: templates for two GET routes do not let anyone write a
translation, and 38.3 stays blocked until BL-02 lands. The Ritrovo unblock order
below depends on #74 rather than repeating it.

RUSTSEC-2026-0285 has no row on this page: it was raised after the verification
pass that produced it. It belongs with BL-75 and BL-76 in the advisory group and
should get a row when the next pass runs.

## From tracing and performance tests (BG14)

What the request profile, the performance tests and a 20,000,000 post site
(`trovato generate --items 20000000`) showed, with nothing fixed: BG14 measured
and recorded, and fixing is separate work. The timings are medians over three
runs of 2,000 requests from 8 clients on a Mac Studio, release build, tracing
off (`scripts/bench.sh`). These rows are new since the 2026-09-17 verification
the [Tally](#tally) counts from and are not folded into it.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-164 (G-FEED-500-UNDER-LOAD) | `/blog/feed.xml` answers 500 to part of a burst: in the second of three back-to-back runs, 120 to 274 of 2,000 requests from 8 clients failed, on `main` and on every BG14 branch alike, and the first and third runs had none. Nothing is logged for them. Not investigated; the pattern (one run in three, every binary) points at something that expires or refreshes on a timer. | `crates/kernel/src/routes/feed.rs` (`build_feed_router`) | open | 1.0.x | n/a |
| BL-165 (G-SEARCH-COUNTS-EVERY-MATCH) | A one-word search takes about 7 seconds at 20,000,000 posts (6.1 to 9.3 s over five requests). Both of its slow statements cross the alert threshold: the `SELECT COUNT(*), numnode(to_tsquery(...))` that counts every match for the pager, and the page of results after it. The common word matches millions of posts, and the count reads all of them to number the pages. (B307 changed the count's `websearch_to_tsquery` call to `to_tsquery` with a hand-built prefix query; the same statement is still the slow one.) | `crates/kernel/src/search/mod.rs:460-486` (the count), `:493-579` (the page) | open | 1.0.x | n/a |
| BL-166 (G-TAG-PAGE-SLOW-AT-SCALE) | A tag page (`/blog/tag/topic-1`, about 80,000 posts tagged) takes 214 ms at the median at 20,000,000 posts, against 12 ms for an item page on the same site; it runs 15 statements warm in `performance_test`. Not explained yet; the gather selects posts by a tag held in `fields`. **BG11p7:** the counting scan (B399) was the likely cause, not measured at scale: it read up to 1,000 candidates by `OFFSET` from the field index to place the page and count the total, then read the page again. A tag page now reads `item_tag_index` by keyset, a batch of the page and one more entry, with no total and no count: one statement where there were two, so `performance_test` records 14 statements cold and 9 warm for a visitor (15 and 10 before; the 15 above is the cold count), 19 and 12 signed in (20 and 13). Latency at 20,000,000 posts not measured again. | the `trovato_blog` tag gather; `crates/kernel/src/gather/tag_cursor.rs` | fixed | closed | n/a |
| BL-167 (G-LISTINGS-COST-FOUR-ITEM-PAGES) | The front page and the feed each take 40 to 43 ms at the median at 20,000,000 posts, four times an item page (10 ms), and the front page runs 14 statements warm and 16 cold for a signed-out visitor (`performance_counts/`). These are the budgets BG11 starts from. | `crates/kernel/tests/fixtures/performance_counts/` (`front.*`, `feed.*`) | open | post | n/a |
| BL-168 (G-LOG-LINES-CARRY-URLS-AND-KEYS) | Four log lines carry what the telemetry spans are kept free of. Outgoing request warnings log the full URL, query string included; a Redis set failure logs the full cache key; the AI assist error logs reqwest's error, which carries the URL; sqlx's slow statement warning logs the whole SQL text, with any literal `format!` built into it. None was introduced by BG14; the spans, metrics and `Server-Timing` are checked by `telemetry_privacy_test`, the log at warn level is not. | `crates/kernel/src/host/http.rs:145-266`; `crates/kernel/src/cache/mod.rs:88`; `crates/kernel/src/routes/api_ai_assist.rs:159`; sqlx's `QueryLogger` | open | 1.0.x | n/a |
| BL-169 (G-FRONT-PAGE-LOOKUP-UNCOUNTED) | The front page's path lookup runs before the request profile starts, so its one statement on a cold `/` is in no count, no span and no `Server-Timing`. | `crates/kernel/src/routes/front.rs` (`with_front_page`, outside `track_request_timing`) | open | post | n/a |
| BL-170 (G-SQLX-EVENT-BUILT-PER-STATEMENT) | With the query listener installed, sqlx builds its statement event (the summary and a copy of the SQL) for every statement, in a request or not, whenever `RUST_LOG` has no DEBUG directive: `tracing-subscriber`'s per-layer filters cannot make `enabled!` say no for one layer. Under the default `RUST_LOG` of the time (`tower_http=debug`, until B428) sqlx already did this before BG14 through the `log` bridge. A listener that is a whole subscriber of its own, or an upstream change, would remove it. | `crates/kernel/src/telemetry/query_listener.rs` (module docs) | open | post | n/a |
| BL-171 (G-PER-REQUEST-SMALL-ALLOCATIONS) | Two small costs on every request: the `Server-Timing` detail check clones the signed-in `User` out of the cache to read one flag, and recording a tap's duration allocates two label strings per plugin call. Neither shows in the benchmarks. | `crates/kernel/src/middleware/query_profiler.rs` (`shows_detail`); `crates/kernel/src/metrics/mod.rs` (`record_tap`) | open | post | n/a |

## From the admin screens pass (B358)

Closing BL-82 and BL-83 (above) by moving `robots_txt_custom`, the AI crawler
toggles and a declared plugin setting onto an admin screen turned up one more
variable in the same shape, left open rather than folded into either closed
row.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-175 (`trovato_ai.field_rules`) | A structured list of AI field rules, settable only by config import, like `robots_txt_custom` was. It does not fit `[config.settings]`: that declares one scalar value per key, and a rule list is neither scalar nor one value. A screen for it is its own piece of work (an editor for the rule list, not a declared setting), out of scope here. | `plugins/trovato_ai/src/lib.rs:22` (`load_field_rules`); `KNOWN-ISSUES.md` "Some settings have no admin screen" | open | post | additive |


## From the AgriturismoPuro demo (B547)

Building the AgriturismoPuro demo, a holiday house site with one heading per
room and its photos under each, and a page of places to visit, turned up three
display gaps. B547 found and closed all three.

| ID | Finding | Where | Status | Class | Surface |
|---|---|---|---|---|---|
| BL-176 (page wide lightbox) | The lightbox stepped through one gallery's images only, so a page of rooms was one sequence per room, never "5 of 55" across the house; it showed no room heading with the caption; and it swapped images with no transition, setting the dialog's image straight to the full file, so a first visit flashed each photo small and then big. | `static/js/behaviours/lightbox.js`; `crates/kernel/spreads/gallery.spread.toml`; `crates/kernel/looks/image.look.toml` | fixed by B547: the `sequence` (`self` or `page`) and `group_label` settings, a 240 ms crossfade with a 32 px drift (120 ms fade with reduced motion), the thumbnail first at the full size then the decoded full file in place | closed | additive |
| BL-177 (open in maps) | No look let a visitor open a place in a maps app. A site wrote its own links, and a destination only Apple link opens web Apple Maps with an empty From and no route. | `crates/kernel/looks/open_in_maps.look.toml`; `crates/kernel/src/display/maps.rs`; `static/js/behaviours/open-in-maps.js` | fixed by B547: the `open_in_maps` look over a plugin kind's `lat` and `lon` parts or a pair of Float fields, Apple and Google driving links with the builder's start, a disclosure that works without script and that a map plugin's pin popup can reuse | closed | additive |
| BL-178 (sticky bar) | The stock theme's header scrolls away, so on a long page a visitor loses the menu, and sites hand built a bar per page. | `templates/page.html`; `static/js/sticky-bar.js`; `crates/kernel/src/theme/settings.rs` (`sticky_bar`); `crates/kernel/src/theme/regions.rs` (`sticky_bar` region) | fixed by B547: the theme setting `sticky_bar` (the customise screen's Layout box), a bar with Menu, the `sticky_bar` region and Back to top | closed | additive |
## Tally

The three rows of the AgriturismoPuro demo (BL-176 to BL-178) were found and
closed together by B547 and are not in the counts below, which stand as they did
after B358.

123 distinct findings after merging duplicates. By status: 81 open, 5 partly fixed
(BL-03, BL-06, BL-07, BL-21, BL-25), 34 fixed, 2 that do not reproduce, and 1 decided
(BL-109). By class: 23 proposed to block 1.0, 32 to ship in 1.0.x, 32 to wait until
after 1.0, and 35 closed. The two partitions cross at three rows: of the two that do
not reproduce, BL-14 is closed and BL-71 stays in 1.0.x until two consecutive runs
on one database confirm it; and BL-02 is fixed in the kernel and stays in 1.0 for
the SDK half its row names. So the 35 closed are 30 of the first 31 fixed, BL-14,
BL-109, BL-82 and BL-83 (the two latter fixed by B358, see below), and BL-166
(fixed by BG11p7). Everything not
closed — 88 rows — is what "open" means in the paragraph
above, and the five partly fixed rows are inside it, each one open on the half its
row names.

BL-68 closed at B134, which is why the fixed count moved from 30 to 31 and the
1.0 class from 24 to 23.

The 23: BL-01, BL-02, BL-06, BL-07, BL-08, BL-21, BL-22, BL-46, BL-57, BL-67,
BL-73, BL-74, BL-85, BL-87, BL-92, BL-93, BL-98, BL-99, BL-100,
BL-104, BL-112, BL-118, BL-120.

Four of the 30 that stood here before closed in the fix series — BL-09, BL-11,
BL-12 and BL-15 — and BL-112 is new, so that list was three shorter. Three more
have closed since and are gone from it: BL-41 (#92), BL-69 and BL-90 (#93), and
BL-91 (`c137f2b`; its post-1.0 companion BL-110 closed with #169). BL-66
left the list without closing: the 1.0 definition no longer names the security
review, so the row is classed post and the review is welcome rather than
required. The fix series has also closed BL-33 (#96) and BL-116 (#97), neither of
which was in this list. BL-116 and BL-117 are new, which is why the total is 117
rather than 115. These counts were last recomputed from the rows themselves at
#97; the four closes before #96 had updated their own rows without the tally.

The tag1.com relaunch audit added six rows, BL-118 to BL-123: two to the 1.0 list
above and four to 1.0.x, which is why the total is 123. BL-06 moved from open to
partly fixed in the same pass, because #84 had made the sitemap and robots.txt
absolute without the row saying so. Recomputed from the rows at `3c0c0d9`.

B358 closed BL-82 and BL-83, moving each from open to fixed and from its class
(1.0.x and post respectively) to closed: 84 open becomes 82, 31 fixed becomes
33, and the 32 closed becomes 34. It also added BL-175, left open and post like
the rows this page's later sections add, so it is not folded into the 123
here.

The eight Ritrovo added to that list are argued in
[Why these block 1.0](#why-these-block-10) with the rest. Twenty-five findings
additionally carry the **Ritrovo gate** mark, which is a separate thing from the
class: see [How to read a row](#how-to-read-a-row) and
[Ritrovo unblock order](#ritrovo-unblock-order). BL-15 carried a twenty-sixth
until `dcb7b35` closed it; Ritrovo row 38.3 now waits on BL-02 alone.

The Bottega needs check added 25 rows, BL-129 to BL-153, all open: BL-129 classed 1.0
(argued in [Why these block 1.0](#why-these-block-10)), BL-147 and BL-151 1.0.x,
and the other 22 post. The counts and the list above were not recomputed for them.

## Why these block 1.0

Each is argued against the test in [How to read a row](#how-to-read-a-row). Effort
is a rough size: small is an afternoon, medium a few days.

**BL-01, pages rate-limited as API calls.** Day one. A public deployment sits
behind a TLS proxy, and with `TRUSTED_PROXIES` unset (the default) every visitor
shares the proxy's single budget of 100 page GETs a minute. Static assets now have
their own bucket and every limit can be set from the environment or site
configuration, so the operator can tune around it; what is left is that HTML pages
share the API's bucket and the proxy default. Small.

**BL-02, content translation.** Contradicts the definition: a site configured in
two languages cannot be given translated content through the interface, only by
SQL, while 0.102.0's headline was multilingual and KNOWN-ISSUES.md pointed
operators at a plugin that writes nothing. Either a writer ships (a config entity
or an admin form, with a POST handler) or 1.0 says plainly that content
translation is written by SQL or by a plugin. Medium. BL-15, the missing templates
that made both admin routes 500, closed at `dcb7b35`: the two GET screens render
now, which is what makes the absence of a write path the whole of what is left.

**BL-06, relative URLs and the route panic.** Day one for anyone who submits a
sitemap: the protocol requires absolute URLs, as does `hreflang`, and `SITE_URL`
already exists to build them. The startup panic means installing a plugin whose route
happens to match a kernel route stops the site booting, where it should be a refusal
naming the plugin. Small.

**BL-07, the password reset.** Day one, at the first forgotten password: the link is
a 405, and no part of the email flow is a page a browser can use, so the only reset
is a shell command. Small to medium.

**BL-08, inline scripts under the kernel's own CSP.** Day one: account recovery,
session revocation, passkey management
and the admin recovery settings do not work; and two delete buttons lose their
confirmation. The kernel's security header disables its own security features.
Moving the scripts to `static/js/` is additive. Medium.

**BL-21, `body` against `field_body`.** Day one on a default install. The kernel
readers were fixed at #90 — the promoted-items renderer, page metadata, the feed
description, pagefind and the search snippet all read both names through one
helper — so `page` items have their meta, Open Graph and feed descriptions. What
still blocks is the stock blog listing template, which reads `body` alone, so a
teaser in the listing is still empty on a default install; #81 is the one-line
change and is open. Small.

**BL-112, the sign-up link that dead-ends.** Day one, on the page every visitor
who has an account starts from: registration is closed by default, and the login
page offers "Create one" anyway, so the first thing a stranger's readers are shown
is a 404. Guard the link on the registration mode, which means passing the mode to
the template. Small.

**BL-22, listings that cannot link to aliases.** Day one for any listing, the
kernel's own included: every link is `/item/{uuid}`, which serves 200 rather than
redirecting, so a site with aliases publishes two addresses per page and readers
share the ugly one. Medium.

**BL-41, the content admin gating on `is_admin`.** Contradicts the definition for any
site with more than one role: an editor granted content permissions can use the API
and not the screens. And changing who is authorised for what is exactly the change
that should not arrive in a patch release after 1.0. Medium.

**BL-46, cron that nothing drives.** Day one: the stock compose file runs no cron
poker for the main service, no install document mentions one, and scheduled
publishing, enabled by default, silently never publishes. The 1.0 fix need not be a
scheduler; a poker service and a paragraph in the install guide are enough, and an
in-process scheduler can follow as an addition. Small.

**BL-57, the AI provider URL policy.** Two halves. The security half: the SSRF
check the author wrote runs on two of eight outbound paths, misses IPv6 literals and
never resolves hostnames, which is what any reviewer will find first. And day
one: anyone running a local model, which the design document describes as
pointing `base_url` at localhost, is refused with no allowance. One policy: private
addresses refused everywhere unless an operator allows them, enforced at the
resolver. That also gives BL-51 its test allowance. Medium.

**BL-67, the page-builder allowlist.** Not a day one problem: the page builder is
off by default. It blocks for another reason: its own output had to stop needing
`'unsafe-inline'` before `style-src` could drop it (BL-68, closed at B134), which is
why the two had to be designed together and before the tag.

**BL-69, `tap_perm` not dispatched.** Day one for any site with a non-admin role that
uses a stock plugin with its own permission (comments, media, translation): the only
way to grant it is SQL. Contradicts the definition. Additive. Medium.

**BL-73, the committed binary.** The day-one test does not catch it. It blocks
because ROADMAP.md already decided it does ("Before 1.0, one of those"), and a 1.0
source release should not carry a binary its own loader skips. Small.

**BL-74, tutorial part 2.** A stranger learning Trovato follows the tutorial, and
part 2's first build command fails. Small.

**BL-85, one bad template empties the theme.** Day one for anyone who themes a site:
one typo in an override serves every page as a raw dump with status 200 and only a
startup WARN. Fail startup naming the file, or keep the kernel's templates. Small.

**BL-87, the default cron key.** Day one: the key is a published constant, so a site
that never set it has a public cron trigger. Warn at startup, or refuse to serve cron
with the default key outside development. Small.

**BL-90, the permission grid revoking plugin grants.** Contradicts the definition
together with BL-69. With `tap_perm` undispatched the only way a role can hold a
plugin's permission is SQL, and this row means an administrator saving the grid for
an unrelated reason silently takes it back. So a site running any plugin with a
permission cannot be operated through the interface at all: the interface undoes the
only mechanism that works. Revoke only what the grid rendered. Small.

**BL-91, revision history 500.** Fixed in `c137f2b`; the reasoning is kept for the record. Day one, and it needs no plugin: edit any item once
through the admin form and its history page answers 500, as does revert. Revisions
are a headline feature with a screen and an API. Two columns in two queries, or two
attributes on two fields, plus the integration test that edits an item before
loading its history, which is the reason nobody caught it. Small.

**BL-92, no item stage transition.** Contradicts the definition. Stages have a
schema, an admin screen, a gather filter and a documented editorial workflow, and
there is no route, form field, bulk action or host call that moves one item between
them, so the feature can be configured and not used. A site that puts content on a
non-default stage has no way to publish it. The tutorial teaches an editorial
workflow that cannot be performed. Medium.

**BL-93, the default stage ignored on create.** The stage admin screen states in so
many words that the default stage is where new content lands, and nothing reads the
flag. A shipped screen that makes a false statement is worse than a missing feature,
and this one is load bearing: it is how an operator would expect to route incoming
content. Either honour it or take the sentence and the flag out. Small.

**BL-98, interface strings never loaded.** Contradicts the definition for the
feature 0.102.0 led with. A site can declare a second language, negotiate it, serve
it under its own prefix, and every string on the page is still the default
language's, because only the default is ever loaded. `import_translations` exists
with no caller, so a `.po` file cannot be imported by any route, command or config
entity: the tutorial ships one that nothing can read. Multilingual that cannot
translate its own interface is not multilingual. Medium.

**BL-99, two tile types that render nothing.** Day one: an administrator places a
tile through `/admin/structure/tiles`, and a `gather_query` or `menu` tile renders a
titled, empty box on every page it is placed on. Two of the five types the screen
offers do nothing, with no warning on the screen and no script anywhere that would
fill them. Medium.

**BL-100, the search page blank without an index.** Day one on a stock install:
`trovato_search` is disabled by default so no Pagefind index exists, and the search
page hides the results the server rendered and replaces the container with an empty
search box. The server-rendered results stay in the HTML, so a check that greps the
response passes for a page that is blank in a browser. Leave the server results
until the index has actually loaded, which is the progressive enhancement the search
design promises. Small.

**BL-104, the tutorial config set.** Same reason as BL-74, with more surface: the set
ships in the image and the tutorial depends on it from Part 2 onward, so a stranger
learning Trovato meets a 404 in the shipped menu, Italian aliases that answer only at
a doubled prefix, and a form save that drops a field the same set's importer writes.
Three files and a decision about who owns the set. Small.

**BL-118, the missing `clock_time_get` stub.** Day one for anyone who writes a site
plugin, which the tag1.com relaunch did first thing: a plugin built with current
stable Rust loads cleanly and fails on every tap, and nothing at startup says so.
It is also a trap for the kernel's own image, which stays working only while the
toolchain pin stays at 1.96. Stub the import, and make the load fail on any WASI
import the linker cannot satisfy. Small.

**BL-120, anonymous edits through a plugin grant.** Day one on a site that imports
its content and has an access plugin: every imported item's author is the
anonymous user, so the obvious author rule hands anonymous visitors write access.
A kernel that lets one ordinary plugin rule open writes to the public should not
ship as 1.0, whatever the plugin got wrong. Small.

**BL-129, the tenant contract.** Not a day-one defect: it is here because
[Versioning.md](design/Versioning.md) freezes the contract before the tag. Every
host function today answers for the whole install, and `site_config` and
`url_alias` are keyed without a tenant. If several sites on one
install ever come, either those functions start answering for one site, which
changes what an existing call returns after the freeze, or a second set of
functions is added and the first stays unscoped forever, a standing way for a
plugin to read another site's drafts. Deciding which, and writing it into the WIT
and the data model before the tag, is what keeps the choice open. The decision is
small; building it is BL-130 and is not required for 1.0.

### Considered and not blocking

- **BL-16**, themed plugin pages without an `<h1>`: a real accessibility defect and a
  broken SDK promise, but `trovato_contact`, the stock plugin that shows it, is off
  by default. 1.0.x.
- **BL-26**, stale pages after a plugin writes an item: visible, but only on sites
  running a plugin that writes items, and bounded by the cache TTL. 1.0.x.
- **BL-36**, the `db` host's silent nulls: the worst finding for a plugin author and
  invisible to a site operator, and the fix that does not change a frozen function
  is an addition that can land at any time. 1.0.x.
- **BL-61**, `query-raw` accepting writing CTEs: not an escalation, because `raw_sql`
  grants `execute-raw` anyway. Documenting it is 1.0.x; tightening it is a 2.0
  question.
- **BL-82**, `robots_txt_custom` without a screen: was settable only by config
  import, closed by B358, which added a screen. No longer 1.0.x; see the row.
- **BL-119**, two plugins declaring one content type: only a site that redeclares a
  stock plugin's type meets it, and the outcome is muddled metadata, not lost data.
  1.0.x.
- **BL-121**, gather queries not reloaded: fixed in #467 (their routes and feeds were
  built once at boot).

## Ritrovo unblock order

The 26 Ritrovo-gate findings, grouped into twelve batches. Each batch is one
kernel pull request series of a size one session can finish and verify, and the
batches are in the order Ritrovo needs them: A5 editorial, A6 forms, A7 community,
A8 global and API, A9 layout and search. Where a fix serves more than one step it
sits in the earliest batch that needs it.

A batch closes its identifiers. It does not close the Ritrovo rows: those close
when the Ritrovo prompt does its half, which is why the "unblocks" column names
rows rather than claiming them.

**On collisions.** The prompt for this pass asked each batch to say whether it
collides with Core A3, A4 or A5 as those prompts are described in `ROADMAP.md` and
this page. Neither file describes them, and neither does anything else under
`docs/`: a search of `ROADMAP.md`, `KNOWN-ISSUES.md`, `docs/BACKLOG.md` and the
whole of `docs/` for "Core A3", "Core A4" and "Core A5" finds nothing. So the
collision column is written against what this repository does record: the twelve
open pull requests listed in
[The fix series against this page](#the-fix-series-against-this-page), and the
rows already on the 1.0 blocker list. If the Core A prompts exist outside the
repository, their ownership has to be checked against this table by hand before a
batch starts, and the one to check first is BL-69 and BL-02, the two the prompt
named.

### The batches

| Batch | Closes | Unblocks | Surface | Files it touches | Collides with |
|---|---|---|---|---|---|
| **K1 permissions** | BL-69, BL-90 | 35.2, 36.6, D16, P17, P18; most of D8 | additive | `plugin/info_parser.rs` and wherever boot walks the registry, `routes/admin_user.rs`, `config_storage/yaml.rs`, `models/role.rs`, `templates/admin/permissions.html` | BL-69 is already a 1.0 blocker on this page; no open pull request touches it |
| **K2 editorial workflow** | BL-92, BL-93 | 35.3, D3 (with K3), and lets Ritrovo's importer land in Incoming (P3) | **contract change**, twice | `routes/item.rs`, `routes/admin_content.rs`, `models/item.rs`, `models/stage.rs`, `stage/mod.rs`, `host/item.rs`, `crates/wit/kernel.wit`, `templates/admin/content-form.html` | none open; needs K1 first, because a transition is gated on a permission |
| **K3 revisions** | BL-91 (fixed `c137f2b`), BL-110 (fixed #169) | 35.4, D20, D3 (with K2) | additive | `content/item_service.rs`, `content/revision_compare.rs` (the compare, computed from the two `fields` snapshots; `change_summary` is never written), `routes/item.rs`, `templates/admin/revisions.html`, two new templates, `crates/kernel/tests/` | done |
| **K4 delegated administration and batch** | BL-41, BL-102 | 37.2, 39.2, D25 | additive | `routes/helpers.rs`, `routes/admin_content.rs`, `routes/admin.rs`, `batch/service.rs`, a new executor module | BL-41 is already a 1.0 blocker; needs K1 for permissions that exist and K2 for a stage-publish operation to execute |
| **K5 forms reachable** | BL-95, BL-42, BL-103 | 36.1, 36.3, D22, D23, 31.6, P16, and the form half of 36.4, 36.5, D6 | additive | `form/service.rs`, `routes/item.rs`, `routes/auth.rs`, `routes/admin.rs`, `content/item_service.rs`, `content/form.rs` | none open; needs K1 to permission-gate `/system/ajax` |
| **K6 profile and file** | BL-101, BL-107 | 36.7, D15, and 36.4's logo upload | additive if the request body gains a field rather than changing type | `routes/auth.rs`, `templates/user/profile.html`, `routes/plugin_api.rs`, `crates/plugin-sdk/src/types.rs`, `crates/wit/kernel.wit` | needs K5, because the profile form has to be built through `FormService` before a plugin can add to it |
| **K7 item writes through the service** | BL-25, BL-88 | 38.5's write half, P9, P13, D19, and the imported-change half of 37.4 | **contract change**, twice | `host/item.rs`, `content/item_service.rs`, `crates/wit/kernel.wit`, `crates/plugin-sdk/src/`, `docs/plugin-development.md`, `docs/plugin-quick-reference.md` | none open; independent, and the longest lead time of any batch because it needs a decision first |
| **K8 mail and user lookup** | BL-94, BL-72, BL-105 | 37.4 (with K7), 37.6, D10, P11, P12 | BL-72 is a **contract change**; BL-94 and BL-105 are additive | `crates/wit/kernel.wit`, `host/mail.rs`, `host/user.rs`, `tap/request_state.rs`, `cron/mod.rs` | none open; independent |
| **K9 shared queue** | BL-96 | 37.5, D9, and the event half of 36.5 and P6 | additive as a declared shared queue; a change to `queue-push` semantics would be frozen | `host/queue.rs`, `cron/mod.rs`, `plugin/info_parser.rs`, `docs/plugin-queue.md` | touches the same drain as BL-55, which is open and undecided; settle BL-55's per-queue question in the same series |
| **K10 translation write path** | BL-02 | 38.1, 38.3, 38.4, D21, P15 | additive | `routes/admin_translation.rs`, `config_storage/yaml.rs`, `crates/wit/kernel.wit`, `host/`, `content/item_service.rs` | the two templates landed with #74 at `dcb7b35` (BL-15, closed). Do not rewrite them: add the POST handler, the config entity and the host call around them |
| **K11 interface strings and language** | BL-98, BL-104, and BL-97 with them | 38.2, D21 (with K10), 34.4's menu half | additive | `state.rs`, `services/locale.rs`, `main.rs` (a CLI import), `config_storage/yaml.rs`, `docs/tutorial/config/`, `routes/plugin_api.rs`, `crates/plugin-sdk/src/types.rs` | BL-97 carries no gate mark: it is here because A8 step 2 needs it and it is the same file set |
| **K12 layout and search** | BL-99, BL-111, and BL-100 with them | 34.4, D12, 30.3, 30.6, 30.7 | additive | `services/tile.rs`, `static/js/search-init.js`, `static/js/scolta.js`, `templates/search.html`, a new search settings route and template | BL-100 carries no gate mark and is a 1.0 blocker on the day-one test; it is in this batch because it is the same page |

**BL-109 is in no batch.** There is no S3 backend and its removal is a recorded
decision with a named way back. Ritrovo row 39.3 waits on it and therefore cannot
close, which makes 39.3 the one gate this order cannot schedule. That is recorded,
not waived: lifting the mark on 39.3, or reopening S3, is a decision for the person
who made the ruling.

### The critical path

What has to land before each Ritrovo step can start. A step can start when its
"blocks the start" batches are in; the "needed during" batches can land while the
step is running, because the Ritrovo prompt has buildable rows to work on first.

| Ritrovo step | Blocks the start | Needed during | Can start after |
|---|---|---|---|
| A5 editorial | K1 | K2, K3, K4 | K1 |
| A6 forms | K5 | K6 | K1, K5 |
| A7 community | K8 | K7, K9, and K4 for 37.2 | K4, K8 |
| A8 global and API | K10 | K11, and K7 for the write endpoints | K7, K10 |
| A9 layout and search | none | K12, K11 for the switcher | now |

Read down the "blocks the start" column and the order is K1, then K5, then K8 and
K10, with K2, K3 and K4 following K1 as fast as they can be reviewed. K3 is the
one batch with no dependency in either direction and the smallest surface, so it
is the obvious first thing to write while K1 is being designed.

A9 can start today. Ritrovo's own audit proposed moving its first three items to
the front of A4 because they are defects a visitor meets rather than features, and
this order agrees: nothing in K12 waits on anything.

## Frozen-surface findings

[docs/design/Versioning.md](design/Versioning.md) freezes the plugin contract
**before** 1.0 as well as after it, so "lands before the tag" is not a free window: a
contract change now needs the same explicit exception it would need at 2.0. For every
row marked frozen, the practical route is an opt-in addition (a new function, a new
key, a new variant), which is additive and can land in any minor release.

What does have to happen before the tag is **documentation of current behaviour**,
because at 1.0 what the contract documents becomes the promise. These are additive
and small, and each should land before 1.0 even though its row is classed 1.0.x or
post:

- BL-25: the WIT should say `item-api` writes fire no taps.
- BL-36: the WIT should say which column types the `db` host decodes, and that the
  rest arrive as null.
- BL-55: the queue documentation should say concurrency is per plugin.
- BL-61: the SDK should stop calling `query-raw` SELECT-only.
- BL-64: `query-items` should document its order (done in B80.2).

One frozen row has a case for changing code before the tag instead: **BL-59**. The
WIT already documents `save-item` as insert or update by whether the id exists, and
the code does not do that. Making the code match the frozen documentation is a bug
fix to the contract as written; changing the documentation to match the code would
be the contract change. It needs deciding before 1.0 either way.

BL-77 needs no work: the 1.0 tag makes the major version check refuse every 0.x
manifest, pre-freeze or not. Every out-of-tree plugin will have to redeclare its
`api_version` at that tag, which belongs in the 1.0 release notes.

The full list of rows whose obvious fix is frozen: BL-03 (if `get` leaves the
namespace), BL-13 (if the SDK default changes), BL-25, BL-36, BL-38 (if the
defaults go), BL-39, BL-45, BL-50 (if plain returns are reinterpreted), BL-55, BL-59,
BL-61, BL-64 (if the default order changes), BL-65 (if a warning becomes an error),
BL-72, BL-77, BL-88, BL-92 (the `save-item` half only), BL-93, BL-96 (if `queue-push`
changes meaning) and BL-107 (if `ApiRequest::body` changes type).

### The five Ritrovo gates that are contract changes

Of the 26 Ritrovo-gate findings, 21 are additive and five change the contract. Each
one is a decision rather than a patch, and the recommendation for each is here so
that the batch that carries it does not have to make the decision on its own.

- **BL-25, `save-item` through `ItemService`.** Recommend the **opt-in addition
  now**, not the behaviour change: a second function, or a flag on the payload,
  that saves through the service with taps, access checks and cache invalidation,
  leaving today's function as it is. Making the existing one do it would start
  firing taps inside plugins' own writes and could refuse a write that succeeds
  today, and both Argus and Netgrasp are written against the current behaviour.
  The default can flip at 2.0. What must land before 1.0 either way is the WIT
  note saying `item-api` writes fire no taps.
- **BL-88, what `tap_item_insert` is for.** Recommend **before 1.0**, as the
  documentation plus an SDK signature that returns nothing. At the tag what the
  contract documents becomes the promise, and today it promises pre-insert
  validation from a tap that runs after the insert and whose return value nobody
  reads. The real validation belongs on presave (BL-42), which is additive and is
  in the same batch as the forms work.
- **BL-72, mail from background dispatch.** Recommend **before 1.0**. An existing
  host call goes from always failing to sending, which is exactly the change that
  should not arrive in a patch release after the tag, and the present state is
  worse than a gap: it reports that SMTP is not configured on a site that has
  configured it.
- **BL-93, the default stage on create, and BL-92's `save-item` half.** Recommend
  **before 1.0**, together, because they are one decision about what a create with
  no stage means. Today it means Live and the admin screen says it means the
  default stage. Changing it later would move every plugin's content silently.

BL-96 and BL-107 are listed as frozen only for the variant nobody should choose.
Recommend the additive variant in both: a declared shared queue rather than new
meaning for `queue-push`, and a new field on the request record rather than a new
type for `body`.

## Where the sources and the code disagree

So that nobody works from the original write-ups without knowing:

- **Netgrasp `FRICTION.md`** claims verification at API `(1,0)`, which never
  existed; calls five 0.99.0 fixes residual (BL-31, BL-35, BL-43, BL-44, and the
  embedding half of BL-25); lists BL-37 as open after 0.100.0 fixed it; cites
  `crates/kernel/tests/netgrasp_sync_test.rs`, which moved out in `3c72d79`; and has
  two pinning tests (BL-35, BL-36) that cannot detect the kernel change they are
  meant to announce.
- **Argus `M4-FRICTION.md`** had no status note, and the first three of its
  remaining gaps were closed; both are corrected in `jeremyandrews/argus`, where
  Argus moved after 0.104.0, along with a fourth gap (BL-41) that closed at
  0.103.0. The M3 status note misses G-COMMENTS-UNRENDERED
  (BL-58). M1's "the only retry signal is a trap" (BL-50) and M4's "`query-items`
  promises no ordering" (BL-64) are out of date, and M2's base URL finding (BL-57)
  is narrower than the code.
- **trovato.rs `REPORT.md`**: the comments template is in the image (BL-14);
  `/user/recover` is not a working alternative to the dead link (BL-07); the CSP
  blocks five templates, not one (BL-08); re-import does update `changed` (BL-10);
  six entity types require `created`, not one (BL-11); the startup warnings number
  20 on a default install, not seventeen (BL-13); `item-api` has four functions and
  Argus uses three (BL-19); and the "site-fixable" contact form errors are plugin
  markup in this repository (BL-23).
- **Ritrovo `FRICTION.md`** is the most accurate of the source documents: nothing in
  it was contradicted outright, and its file and line citations hold at this
  revision. Three entries are narrower or wider than their text, listed under
  [What the code did not bear out](#what-the-code-did-not-bear-out): the search page
  is blanked by two scripts rather than by the template, the install warning is
  about a missing check rather than a derived path, and the revision fields carry
  `#[serde(default)]`, which is why the defect read as handled.
- **`ROADMAP.md`** said stages are done, and the feature behind the screen cannot be
  used at all (BL-92, BL-93). Corrected in the same change as this page.
- **`KNOWN-ISSUES.md`** had four descriptions the code contradicted, corrected with
  BL-68, BL-69, BL-72 and BL-81, and the bookkeeping errors below.
- **`docs/design/ai-integration.md:371`** describes a local model as a localhost
  `base_url`, which the admin form refuses (BL-57).
- **The `d3f4cd7` commit message** calls per-plugin queue concurrency the documented
  model; the queue documentation says concurrency is honoured and does not say per
  plugin (BL-55).

## Bookkeeping corrected alongside this page

Not findings about the kernel, but errors in the files that describe it, all
verified on 2026-09-17 and corrected in the same change:

- `KNOWN-ISSUES.md` still described `argus_notify_test` as timing-sensitive.
  `d3f4cd7` (#67) made the test arrange the ordering it asserts. The entry is gone.
- The changelog credited that fix to `#66`, which is the issue it closed; the pull
  request is `#67`. The entry also sat inside the tagged `v0.102.0` section although
  it merged after the tag (`20baa12`); `docs/RELEASING.md` says such entries
  accumulate under `## Unreleased`, so it moved there.
- `KNOWN-ISSUES.md` and `ROADMAP.md` said the runtime is on wasmtime 47.0.3.
  `Cargo.lock` has 47.0.4 since `a3357b5` (#65).
- `KNOWN-ISSUES.md` said content translations are what `trovato_content_translation`
  handles per item. That plugin is 46 lines declaring one permission and two menu
  entries, and nothing outside the tests inserts an `item_translation` row (BL-02).
- The four descriptions corrected with BL-68, BL-69, BL-72 and BL-81, listed in
  their rows.
- `KNOWN-ISSUES.md` told operators to grant a plugin's permissions by SQL and keep
  them in the config file afterwards. Saving the permission grid revokes them
  (BL-90), so there is no durable path at all; corrected.
- `KNOWN-ISSUES.md` said `trovato_locale` handles interface strings at
  `/admin/config/locale` by importing `.po` files. It implements `tap_menu` and
  `tap_perm` only, declares no host interfaces and exports no `tap_api`, and nothing
  calls `LocaleService::import_translations` (BL-98); corrected.
